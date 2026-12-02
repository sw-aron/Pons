//! The remote transport: `ponsd` over HTTP, for the phone app and other
//! machines. Off unless `--http <addr>` is passed or `listen` is set in
//! `~/.pons/remote.toml`. Meant to sit behind Cloudflare Tunnel on
//! localhost; see "Remote access" in docs/SPEC.md.
//!
//! - `GET /v1/health`: no auth; name, version and protocol.
//! - `POST /v1/rpc`: body is the Unix socket's envelope
//!   (`{"id", "repo", "method", "params"}`), reply is its `Reply`.
//! - `POST /v1/op/<name>`: helpers that run in the daemon's process instead
//!   of being one request (`repos`, `agents`, `agent_log`, `test`,
//!   `land_tested`, `agent_start`, `agent_stop`); reply `{"result"}` or
//!   `{"error"}`.
//! - `GET /v1/events`: Server-Sent Events, one `data:` line per event.
//! - `GET /v1/whoami`: the calling token's name and scope.
//!
//! Every route but health needs `Authorization: Bearer <device token>` with
//! enough scope, and a Cloudflare Access assertion when that's configured.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderMap};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, StatusCode};
use hyper_util::rt::TokioIo;
use pons_api::{Envelope, Reply, Request};
use pons_core::remote::{CfAccess, Scope, TokenRecord};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::{Daemon, events, log};

type Body = UnsyncBoxBody<Bytes, Infallible>;
type HttpRequest = hyper::Request<Incoming>;
type HttpResponse = hyper::Response<Body>;

/// Largest request body accepted.
const MAX_BODY: usize = 4 << 20;
/// Failed authentications allowed per client per window before 429s.
const MAX_FAILURES: u32 = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);

pub struct Remote {
    daemon: Daemon,
    cf_access: Option<CfAccess>,
    failures: Mutex<HashMap<String, (Instant, u32)>>,
}

/// Bind the listener (so the caller can report the real port) and serve it
/// in the background.
pub async fn start(
    daemon: Daemon,
    listen: &str,
    cf_access: Option<CfAccess>,
) -> anyhow::Result<SocketAddr> {
    let listener = TcpListener::bind(listen)
        .await
        .map_err(|e| anyhow::anyhow!("binding {listen}: {e}"))?;
    let addr = listener.local_addr()?;
    if !addr.ip().is_loopback() {
        log(&format!(
            "remote: WARNING: listening on non-loopback {addr}; anyone who can reach it can try tokens. Prefer 127.0.0.1 behind Cloudflare Tunnel."
        ));
    }
    if cf_access.is_some() {
        log(
            "remote: Cloudflare Access assertions required (claims are checked; signature verification is a TODO, see SPEC)",
        );
    }
    let remote = Arc::new(Remote {
        daemon,
        cf_access,
        failures: Mutex::new(HashMap::new()),
    });
    tokio::spawn(async move {
        loop {
            let (stream, peer) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    log(&format!("remote: accept failed: {e}"));
                    continue;
                }
            };
            let remote = remote.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req| {
                    let remote = remote.clone();
                    async move { Ok::<_, Infallible>(remote.route(peer, req).await) }
                });
                if let Err(e) = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                {
                    log(&format!("remote: connection error: {e}"));
                }
            });
        }
    });
    Ok(addr)
}

fn full(status: StatusCode, content_type: &str, body: impl Into<Bytes>) -> HttpResponse {
    hyper::Response::builder()
        .status(status)
        .header(CONTENT_TYPE, content_type)
        .body(Full::new(body.into()).boxed_unsync())
        .expect("valid response")
}

fn json_response(status: StatusCode, value: &Value) -> HttpResponse {
    full(status, "application/json", value.to_string())
}

fn error(status: StatusCode, message: &str) -> HttpResponse {
    json_response(status, &json!({ "error": message }))
}

/// Why a request isn't allowed.
#[derive(Debug, PartialEq)]
enum Denied {
    Unauthorized(String),
    TooMany,
}

impl Remote {
    async fn route(&self, peer: SocketAddr, req: HttpRequest) -> HttpResponse {
        let method = req.method().clone();
        let path = req.uri().path().to_owned();
        if method == Method::GET && path == "/v1/health" {
            let mut info = pons_api::ping_info();
            info["ok"] = true.into();
            return json_response(StatusCode::OK, &info);
        }
        let token = match self.authenticate(peer.ip(), req.headers()) {
            Ok(token) => token,
            Err(Denied::TooMany) => {
                return error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many failed authentications; try again in a minute",
                );
            }
            Err(Denied::Unauthorized(why)) => return error(StatusCode::UNAUTHORIZED, &why),
        };
        match (method, path.as_str()) {
            (Method::GET, "/v1/whoami") => json_response(
                StatusCode::OK,
                &json!({ "id": token.id, "name": token.name, "scope": token.scope }),
            ),
            (Method::GET, "/v1/events") => events_stream(),
            (Method::POST, "/v1/rpc") => match read_json::<Envelope>(req).await {
                Ok(envelope) => self.rpc(&token, envelope).await,
                Err(response) => response,
            },
            (Method::POST, p) if p.starts_with("/v1/op/") => {
                let name = p.trim_start_matches("/v1/op/").to_owned();
                match read_json::<Value>(req).await {
                    Ok(args) => self.op(&token, &name, args).await,
                    Err(response) => response,
                }
            }
            _ => error(StatusCode::NOT_FOUND, "no such endpoint"),
        }
    }

    /// Check the Cloudflare Access assertion (when configured) and the
    /// bearer token, counting failures per client.
    fn authenticate(&self, ip: IpAddr, headers: &HeaderMap) -> Result<TokenRecord, Denied> {
        // Behind Cloudflare every request comes from cloudflared on
        // localhost, so key on the client address Cloudflare reports.
        let client = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .unwrap_or_else(|| ip.to_string());
        {
            let mut failures = self.failures.lock().expect("rate limiter poisoned");
            let now = Instant::now();
            failures.retain(|_, (start, _)| now.duration_since(*start) < FAILURE_WINDOW);
            if failures
                .get(&client)
                .is_some_and(|(_, n)| *n >= MAX_FAILURES)
            {
                return Err(Denied::TooMany);
            }
        }
        let result = self.check_credentials(headers);
        if result.is_err() {
            let mut failures = self.failures.lock().expect("rate limiter poisoned");
            let entry = failures
                .entry(client.clone())
                .or_insert((Instant::now(), 0));
            entry.1 += 1;
            log(&format!("remote: refused {client}: authentication failed"));
        }
        result
    }

    fn check_credentials(&self, headers: &HeaderMap) -> Result<TokenRecord, Denied> {
        if let Some(cf) = &self.cf_access {
            let assertion = headers
                .get("cf-access-jwt-assertion")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    Denied::Unauthorized("missing Cloudflare Access assertion".into())
                })?;
            check_cf_access_claims(assertion, cf, unix_now()).map_err(Denied::Unauthorized)?;
        }
        let presented = headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .ok_or_else(|| {
                Denied::Unauthorized("missing `Authorization: Bearer <token>`".into())
            })?;
        let tokens = pons_core::remote::list_tokens().map_err(|e| {
            log(&format!("remote: reading tokens: {e}"));
            Denied::Unauthorized("token store unreadable".into())
        })?;
        pons_core::remote::find_token(&tokens, presented)
            .cloned()
            .ok_or_else(|| Denied::Unauthorized("invalid or revoked token".into()))
    }

    async fn rpc(&self, token: &TokenRecord, mut envelope: Envelope) -> HttpResponse {
        if matches!(envelope.request, Request::Init { .. }) {
            return error(StatusCode::FORBIDDEN, "init runs only on the host");
        }
        let needed = envelope.request.required_scope();
        if !token.scope.allows(needed) {
            return error(
                StatusCode::FORBIDDEN,
                &format!(
                    "this needs a {needed} token; {:?} is {}",
                    token.name, token.scope
                ),
            );
        }
        if envelope.request != Request::Ping
            && let Err(response) = registered(&envelope.repo)
        {
            return response;
        }
        // Over remote, the approving human is the token's device name, not
        // whatever the client claims.
        if let Request::Approve { actor, .. } = &mut envelope.request {
            *actor = format!("human:{}", token.name);
        }
        let id = envelope.id;
        let reply = match crate::handle(&self.daemon, envelope).await {
            Ok(result) => Reply {
                id,
                result: Some(result),
                error: None,
            },
            Err(error) => Reply {
                id,
                result: None,
                error: Some(error),
            },
        };
        json_response(
            StatusCode::OK,
            &serde_json::to_value(reply).expect("reply serializes"),
        )
    }

    async fn op(&self, token: &TokenRecord, name: &str, args: Value) -> HttpResponse {
        let Some(needed) = op_scope(name) else {
            return error(StatusCode::NOT_FOUND, &format!("no op named {name:?}"));
        };
        if !token.scope.allows(needed) {
            return error(
                StatusCode::FORBIDDEN,
                &format!(
                    "{name} needs a {needed} token; {:?} is {}",
                    token.name, token.scope
                ),
            );
        }
        let result = match run_op(name, args).await {
            Ok(Ok(value)) => json!({ "result": value }),
            Ok(Err(e)) => json!({ "error": e }),
            Err(response) => return response,
        };
        json_response(StatusCode::OK, &result)
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn read_json<T: serde::de::DeserializeOwned>(req: HttpRequest) -> Result<T, HttpResponse> {
    let bytes = Limited::new(req.into_body(), MAX_BODY)
        .collect()
        .await
        .map_err(|e| error(StatusCode::PAYLOAD_TOO_LARGE, &format!("reading body: {e}")))?
        .to_bytes();
    let bytes = if bytes.is_empty() {
        Bytes::from_static(b"{}")
    } else {
        bytes
    };
    serde_json::from_slice(&bytes)
        .map_err(|e| error(StatusCode::BAD_REQUEST, &format!("bad request: {e}")))
}

/// Remote callers may only touch repos registered on this machine
/// (`pons repos list`), not any path on disk.
#[allow(clippy::result_large_err)]
fn registered(path: &Path) -> Result<PathBuf, HttpResponse> {
    let not_found = || {
        error(
            StatusCode::FORBIDDEN,
            "not a registered repo on this host (see `pons repos add`)",
        )
    };
    let root = pons_engine::find_root(path).map_err(|_| not_found())?;
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    let root_c = canonical(&root);
    let repos = pons_core::registry::list()
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    if repos
        .iter()
        .any(|r| canonical(Path::new(&r.path)) == root_c)
    {
        Ok(root)
    } else {
        Err(not_found())
    }
}

fn op_scope(name: &str) -> Option<Scope> {
    match name {
        "repos" | "agents" | "agent_log" => Some(Scope::Read),
        "test" | "land_tested" | "agent_start" | "agent_stop" => Some(Scope::Write),
        _ => None,
    }
}

#[derive(Deserialize)]
struct RepoLane {
    repo: PathBuf,
    lane: String,
}

#[derive(Deserialize)]
struct AgentsArgs {
    #[serde(default)]
    repo: Option<PathBuf>,
}

#[derive(Deserialize)]
struct AgentLogArgs {
    repo: PathBuf,
    lane: String,
    #[serde(default)]
    kb: Option<usize>,
}

#[derive(Deserialize)]
struct AgentStartArgs {
    repo: PathBuf,
    lane: String,
    task: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

fn args<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HttpResponse> {
    serde_json::from_value(value)
        .map_err(|e| error(StatusCode::BAD_REQUEST, &format!("bad arguments: {e}")))
}

fn to_json<T: serde::Serialize>(r: Result<T, String>) -> Result<Value, String> {
    r.and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())
}

/// Ops run in this process; their repo requests go back through the
/// daemon's socket (`main` points `$PONS_SOCKET` at it), so the repo's
/// owner thread stays the only writer.
#[allow(clippy::result_large_err)]
async fn run_op(name: &str, value: Value) -> Result<Result<Value, String>, HttpResponse> {
    Ok(match name {
        "repos" => to_json(pons_api::repos()),
        "agents" => {
            let a: AgentsArgs = args(value)?;
            let root = a.repo.as_deref().map(registered).transpose()?;
            blocking(move || to_json(pons_api::agent_list(root.as_deref())))
                .await
                .and_then(|r| r)
        }
        "agent_log" => {
            let a: AgentLogArgs = args(value)?;
            let root = registered(&a.repo)?;
            let max = a.kb.unwrap_or(64) * 1024;
            blocking(move || to_json(pons_api::agent_log(&root, &a.lane, max)))
                .await
                .and_then(|r| r)
        }
        "agent_stop" => {
            let a: RepoLane = args(value)?;
            let root = registered(&a.repo)?;
            blocking(move || to_json(pons_api::agent_stop(&root, &a.lane)))
                .await
                .and_then(|r| r)
        }
        "test" => {
            let a: RepoLane = args(value)?;
            let root = registered(&a.repo)?;
            to_json(pons_api::test(&root, &a.lane).await)
        }
        "land_tested" => {
            let a: RepoLane = args(value)?;
            let root = registered(&a.repo)?;
            to_json(pons_api::land_tested(&root, &a.lane).await)
        }
        "agent_start" => {
            let a: AgentStartArgs = args(value)?;
            let root = registered(&a.repo)?;
            let agent = a.agent.unwrap_or_else(|| "claude".to_owned());
            to_json(
                pons_api::agent_start(&root, &a.lane, &a.task, &agent, a.model.as_deref()).await,
            )
        }
        _ => {
            return Err(error(
                StatusCode::NOT_FOUND,
                &format!("no op named {name:?}"),
            ));
        }
    })
}

/// `GET /v1/events`: each daemon event as an SSE `data:` line, with a
/// comment every 15 seconds so proxies keep the connection open.
fn events_stream() -> HttpResponse {
    let rx = events::subscribe();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let stream = futures::stream::unfold((rx, heartbeat), |(mut rx, mut heartbeat)| async move {
        let text = tokio::select! {
            event = rx.recv() => match event {
                Ok(event) => format!("data: {event}\n\n"),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => format!(": dropped {n} events\n\n"),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            },
            _ = heartbeat.tick() => ": keep-alive\n\n".to_owned(),
        };
        Some((
            Ok::<_, Infallible>(Frame::data(Bytes::from(text))),
            (rx, heartbeat),
        ))
    });
    hyper::Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream")
        .header(CACHE_CONTROL, "no-cache")
        .body(StreamBody::new(stream).boxed_unsync())
        .expect("valid response")
}

/// Check a Cloudflare Access assertion's claims: audience, issuer (the team
/// domain) and expiry.
///
/// TODO(remote): verify the RS256 signature against the team's JWKS
/// (`https://<team_domain>/cdn-cgi/access/certs`). Until then this is
/// defence in depth only: the real protection is that ponsd listens on
/// localhost and cloudflared (behind Access) is the only way in.
fn check_cf_access_claims(assertion: &str, cf: &CfAccess, now: u64) -> Result<(), String> {
    let bad = |why: &str| format!("Cloudflare Access assertion rejected: {why}");
    let mut parts = assertion.split('.');
    let (Some(_header), Some(payload), Some(_signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad("not a JWT"));
    };
    let payload = base64url_decode(payload).ok_or_else(|| bad("payload isn't base64url"))?;
    let claims: Value = serde_json::from_slice(&payload).map_err(|_| bad("payload isn't JSON"))?;
    let aud_ok = match &claims["aud"] {
        Value::String(a) => a == &cf.aud,
        Value::Array(list) => list.iter().any(|a| a.as_str() == Some(&cf.aud)),
        _ => false,
    };
    if !aud_ok {
        return Err(bad("wrong audience"));
    }
    let issuer = format!(
        "https://{}",
        cf.team_domain
            .trim_start_matches("https://")
            .trim_end_matches('/')
    );
    if claims["iss"].as_str() != Some(issuer.as_str()) {
        return Err(bad("wrong issuer"));
    }
    match claims["exp"].as_u64() {
        Some(exp) if exp > now => Ok(()),
        _ => Err(bad("expired")),
    }
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for c in input.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(data: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let n =
                chunk.iter().fold(0u32, |acc, b| (acc << 8) | *b as u32) << (8 * (3 - chunk.len()));
            for i in 0..=chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    }

    #[test]
    fn base64url_round_trips() {
        for s in ["", "a", "ab", "abc", "{\"aud\":[\"x\"]}"] {
            assert_eq!(base64url_decode(&b64(s.as_bytes())).unwrap(), s.as_bytes());
        }
        assert!(base64url_decode("a*b").is_none());
    }

    #[test]
    fn cf_access_claims() {
        let cf = CfAccess {
            team_domain: "team.cloudflareaccess.com".into(),
            aud: "aud1".into(),
        };
        let jwt = |claims: Value| format!("e30.{}.sig", b64(claims.to_string().as_bytes()));
        let good =
            json!({ "aud": ["aud1"], "iss": "https://team.cloudflareaccess.com", "exp": 200 });
        assert!(check_cf_access_claims(&jwt(good.clone()), &cf, 100).is_ok());
        assert!(
            check_cf_access_claims(&jwt(good), &cf, 300)
                .unwrap_err()
                .contains("expired")
        );
        let wrong_aud =
            json!({ "aud": "other", "iss": "https://team.cloudflareaccess.com", "exp": 200 });
        assert!(check_cf_access_claims(&jwt(wrong_aud), &cf, 100).is_err());
        let wrong_iss = json!({ "aud": "aud1", "iss": "https://evil.example", "exp": 200 });
        assert!(check_cf_access_claims(&jwt(wrong_iss), &cf, 100).is_err());
        assert!(check_cf_access_claims("nope", &cf, 100).is_err());
    }

    #[test]
    fn op_scopes() {
        assert_eq!(op_scope("agents"), Some(Scope::Read));
        assert_eq!(op_scope("agent_start"), Some(Scope::Write));
        assert_eq!(op_scope("rm_rf"), None);
    }
}
