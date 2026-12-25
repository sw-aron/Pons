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
//!   `land_tested`, `agent_start`, `agent_stop`, the agent-chat ops
//!   `agent_send` and `agent_chat_log` (#67), the agent-queue ops
//!   `agent_queue` and `agent_unqueue` (#80), the change-set ops
//!   `sets`, `set_status`, `set_land`, and the lane-preview ops `previews`,
//!   `preview_status`, `preview_logs`, `preview_start`, `preview_stop`,
//!   the git-account ops `accounts` (read), `account_default` and
//!   `account_remove` (owner, like secrets; never tokens; #97), the task
//!   ops (#79) `tasks`, `task_status`, `task_new`, `task_split`,
//!   `task_step`, `task_retry`, `task_land`, `task_rm`, the phone push ops
//!   `push_register`, `push_unregister`, `push_devices`, `push_test`, which
//!   act on the calling token's own phone, and `notify_list`, `notify_set`
//!   for the `pons notify` switches, and the paired-device ops `paired_devices`,
//!   `paired_device_rename`, `paired_device_scope`, `paired_device_remove` (#146));
//!   reply `{"result"}` or `{"error"}`.
//! - `GET /v1/events`: Server-Sent Events, one `data:` line per event.
//! - `POST /v1/github/webhook`: GitHub App deliveries (#135), authenticated
//!   by their `X-Hub-Signature-256` instead of a device token.
//! - `/v1/peers/*`: the owner's other machines asking to be let in (L117);
//!   see `crate::peers`.
//! - `GET /v1/whoami`: the calling token, principal, role and scope.
//! - `/v1/git/<repo name>/...`: git's smart HTTP protocol for a registered
//!   repo (clone and fetch need read; push needs approve, since it moves
//!   trunk without checks), served by `git http-backend`. The cloud tier
//!   (#15): local Pons repos clone from and push to a host this way.
//!
//! Every route but health and the webhook needs `Authorization: Bearer <device token>`, and a
//! Cloudflare Access assertion with a valid signature when that's configured.
//! Each request and op is then checked against `~/.pons/permissions.toml`
//! (`pons_core::permissions`): the principal (the Access email when there is
//! one, else the token's name) needs the action's role, capped by the token's
//! scope.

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
use pons_core::permissions::{Action, Decision, Principal};
use pons_core::remote::{CfAccess, TokenRecord};
use pons_core::tailscale;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::access::Verifier;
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
    access: Option<Verifier>,
    failures: Mutex<HashMap<String, (Instant, u32)>>,
    /// When each token's last-seen entry was last written (#146).
    seen: Mutex<HashMap<String, Instant>>,
}

/// Write a token's last-seen time at most this often, so authenticating
/// doesn't become a file write per request.
const SEEN_EVERY: Duration = Duration::from_secs(60);

/// Where to serve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A fixed address (`--http`, or `listen` in remote.toml).
    Addr(String),
    /// This machine's Tailscale addresses on this port, accepting only
    /// tailnet peers and loopback.
    Tailscale { port: u16 },
}

/// The listener's state, shared with `ping` so `pons remote status`,
/// `pons daemon status` and the app can show it.
#[derive(Clone, Debug, Default, Serialize)]
pub struct State {
    /// `listen` or `tailscale`.
    pub mode: &'static str,
    /// `starting`, `listening`, `waiting` (for Tailscale), `retrying` (the
    /// bind failed) or `error` (bad config; not retried).
    pub state: &'static str,
    /// What went wrong, or what it's waiting for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Bound addresses, e.g. `127.0.0.1:7878`, `[fd7a:115c:a1e0::1]:7878`.
    pub addrs: Vec<String>,
    /// The URL to give clients: the MagicDNS one when known, else the IP one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub magicdns_url: Option<String>,
    /// Seconds until the next attempt while waiting or retrying.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_in_secs: Option<u64>,
}

pub type Shared = Arc<Mutex<Option<State>>>;

/// Longest wait between bind attempts.
const MAX_RETRY: Duration = Duration::from_secs(60);

/// First wait between bind attempts (`$PONS_REMOTE_RETRY_MS` for tests).
fn first_retry() -> Duration {
    std::env::var("PONS_REMOTE_RETRY_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(1))
}

fn set_state(shared: &Shared, state: State) {
    *shared.lock().expect("remote state poisoned") = Some(state);
}

/// Serve remote clients in the background. Never fails: a listener that
/// can't bind yet (the address isn't up, Tailscale isn't running, the port
/// is taken) is logged and retried with backoff, so ponsd keeps serving
/// its socket whatever happens here.
pub fn start(daemon: Daemon, target: Target, cf_access: Option<CfAccess>, shared: Shared) {
    let mode = match target {
        Target::Addr(_) => "listen",
        Target::Tailscale { .. } => "tailscale",
    };
    let access = match cf_access.map(Verifier::new).transpose() {
        Ok(access) => access,
        Err(e) => {
            // Fail closed: without a verifier, don't serve at all.
            log(&format!(
                "remote: not serving: Cloudflare Access config: {e}"
            ));
            set_state(
                &shared,
                State {
                    mode,
                    state: "error",
                    detail: Some(format!("Cloudflare Access config: {e}")),
                    ..Default::default()
                },
            );
            return;
        }
    };
    if let Some(v) = &access {
        log(&format!(
            "remote: Cloudflare Access assertions required (signing keys from {})",
            v.certs_url()
        ));
    }
    set_state(
        &shared,
        State {
            mode,
            state: "starting",
            ..Default::default()
        },
    );
    let remote = Arc::new(Remote {
        daemon,
        access,
        failures: Mutex::new(HashMap::new()),
        seen: Mutex::new(HashMap::new()),
    });
    tokio::spawn(run(remote, target, shared));
}

/// Why a bind attempt didn't produce a listener.
enum NotYet {
    /// Tailscale isn't up (no address found).
    Waiting(String),
    /// Binding failed.
    Bind(String),
}

/// Bound listeners and what to report about them.
struct Bound {
    listeners: Vec<TcpListener>,
    state: State,
}

async fn bind_target(target: &Target) -> Result<Bound, NotYet> {
    match target {
        Target::Addr(listen) => {
            let listener = TcpListener::bind(listen.as_str())
                .await
                .map_err(|e| NotYet::Bind(format!("binding {listen}: {e}")))?;
            let addr = listener
                .local_addr()
                .map_err(|e| NotYet::Bind(e.to_string()))?;
            let ip = addr.ip();
            if ip.is_loopback() {
                // The intended Cloudflare Tunnel setup; nothing to say.
            } else if tailscale::is_tailscale_ip(ip) {
                log(&format!(
                    "remote: {addr} is a Tailscale address. `pons daemon serve-remote --tailscale` also waits for Tailscale to come up and accepts only tailnet peers."
                ));
            } else {
                log(&format!(
                    "remote: WARNING: listening on non-loopback {addr}; anyone who can reach it can try tokens. Prefer 127.0.0.1 behind Cloudflare Tunnel, or `pons daemon serve-remote --tailscale`."
                ));
            }
            let url = Some(format!("http://{addr}"));
            Ok(Bound {
                listeners: vec![listener],
                state: State {
                    mode: "listen",
                    state: "listening",
                    addrs: vec![addr.to_string()],
                    url: url.clone(),
                    ip_url: url,
                    ..Default::default()
                },
            })
        }
        Target::Tailscale { port } => {
            let port = *port;
            let info = tokio::task::spawn_blocking(tailscale::discover)
                .await
                .ok()
                .flatten()
                .ok_or_else(|| {
                    NotYet::Waiting(
                        "waiting for Tailscale (not running, signed out, or not installed)".into(),
                    )
                })?;
            let mut listeners = Vec::new();
            let mut addrs = Vec::new();
            let mut errors = Vec::new();
            for ip in info.addrs() {
                let addr = SocketAddr::new(ip, port);
                match TcpListener::bind(addr).await {
                    Ok(l) => {
                        addrs.push(l.local_addr().unwrap_or(addr).to_string());
                        listeners.push(l);
                    }
                    Err(e) => errors.push(format!("binding {addr}: {e}")),
                }
            }
            if listeners.is_empty() {
                return Err(NotYet::Bind(errors.join("; ")));
            }
            for e in &errors {
                log(&format!("remote: {e} (serving the other address)"));
            }
            let magicdns_url = info.magicdns_url(port);
            let ip_url = info.ip_url(port);
            log(&format!(
                "remote: Tailscale mode: only tailnet peers and this machine may connect; device tokens are still required. Clients use {} (address from {}).",
                magicdns_url.as_deref().or(ip_url.as_deref()).unwrap_or("?"),
                info.source
            ));
            Ok(Bound {
                listeners,
                state: State {
                    mode: "tailscale",
                    state: "listening",
                    addrs,
                    url: magicdns_url.clone().or_else(|| ip_url.clone()),
                    ip_url,
                    magicdns_url,
                    ..Default::default()
                },
            })
        }
    }
}

/// Bind (retrying until it works), then serve.
async fn run(remote: Arc<Remote>, target: Target, shared: Shared) {
    let mode = match target {
        Target::Addr(_) => "listen",
        Target::Tailscale { .. } => "tailscale",
    };
    let mut delay = first_retry();
    let mut last = String::new();
    let bound = loop {
        let (state, detail) = match bind_target(&target).await {
            Ok(bound) => break bound,
            Err(NotYet::Waiting(why)) => ("waiting", why),
            Err(NotYet::Bind(why)) => ("retrying", why),
        };
        // Say it once per new reason, not on every attempt.
        if detail != last {
            log(&format!(
                "remote: {detail}; ponsd keeps running and retries in the background"
            ));
            last = detail.clone();
        }
        set_state(
            &shared,
            State {
                mode,
                state,
                detail: Some(detail),
                retry_in_secs: Some(delay.as_secs().max(1)),
                ..Default::default()
            },
        );
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(MAX_RETRY);
    };
    let tailnet_only = matches!(target, Target::Tailscale { .. });
    for listener in bound.listeners {
        if let Ok(addr) = listener.local_addr() {
            log(&format!("remote: listening on http://{addr}"));
        }
        tokio::spawn(accept_loop(remote.clone(), listener, tailnet_only));
    }
    set_state(&shared, bound.state);
}

async fn accept_loop(remote: Arc<Remote>, listener: TcpListener, tailnet_only: bool) {
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                log(&format!("remote: accept failed: {e}"));
                // e.g. out of file descriptors: don't spin.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if tailnet_only && !tailscale::peer_allowed(peer.ip()) {
            log(&format!(
                "remote: refused {}: not a Tailscale peer",
                peer.ip()
            ));
            drop(stream);
            continue;
        }
        let remote = remote.clone();
        let conn = Conn {
            peer: peer.ip(),
            local: stream.local_addr().ok().map(|a| a.ip()),
        };
        tokio::spawn(async move {
            let service = service_fn(move |req| {
                let remote = remote.clone();
                async move { Ok::<_, Infallible>(remote.route(conn, req).await) }
            });
            if let Err(e) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await
            {
                log(&format!("remote: connection error: {e}"));
            }
        });
    }
}

/// A connection: both ends' addresses, from the socket.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Conn {
    pub peer: IpAddr,
    pub local: Option<IpAddr>,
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

/// Turn a CGI program's output (headers, a blank line, the body) into a
/// response.
fn cgi_response(out: &[u8]) -> HttpResponse {
    let split = out
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, 4))
        .or_else(|| out.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2)));
    let Some((at, len)) = split else {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "git http-backend gave no headers",
        );
    };
    let head = String::from_utf8_lossy(&out[..at]);
    let body = Bytes::copy_from_slice(&out[at + len..]);
    let mut builder = hyper::Response::builder().status(StatusCode::OK);
    for line in head.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if key.eq_ignore_ascii_case("status") {
            let code = value
                .split_whitespace()
                .next()
                .and_then(|c| c.parse::<u16>().ok())
                .and_then(|c| StatusCode::from_u16(c).ok())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            builder = builder.status(code);
        } else {
            builder = builder.header(key.trim(), value);
        }
    }
    builder
        .body(Full::new(body).boxed_unsync())
        .unwrap_or_else(|_| {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "bad headers from git http-backend",
            )
        })
}

/// Why a request isn't allowed.
#[derive(Debug, PartialEq)]
enum Denied {
    Unauthorized(String),
    /// One of the owner's machines (L117) that may not come in.
    Forbidden(String),
    TooMany,
}

/// An authenticated remote caller.
struct Caller {
    token: TokenRecord,
    /// The Access email when Cloudflare Access gave one, else the token.
    principal: Principal,
}

impl Caller {
    /// The actor recorded for this caller's human actions.
    fn human(&self) -> String {
        format!("human:{}", self.principal.actor_name())
    }

    /// Who a remote request says acts, as this machine records it: the one
    /// place a claimed actor is turned into the caller's (L117). A claim to
    /// be an agent is kept from every caller and for every request, a peer
    /// machine's General included: being an agent is less than the owner's
    /// own word, never more, so what only a person does (answer an approval
    /// or a decision, run a `!` command, change the approval mode, queue an
    /// exit, approve protected paths) refuses it downstream with nothing
    /// changed. No claim or a human's is the authenticated principal, never
    /// whichever person the client names. A claim that isn't an actor at all
    /// is refused rather than guessed at.
    fn actor(&self, claim: Option<&str>) -> Result<String, String> {
        let claim = claim.unwrap_or_default().trim();
        if claim.is_empty() {
            return Ok(self.human());
        }
        match claim.parse::<pons_core::Actor>() {
            Ok(actor) if actor.kind == pons_core::ActorKind::Agent => Ok(actor.to_string()),
            Ok(_) => Ok(self.human()),
            Err(e) => Err(format!("who acts must look like kind:name[@model]: {e}")),
        }
    }

    /// Which client this is (L138), from its token alone: a phone ("Pair a
    /// phone"), another of the owner's machines, or another token. What the
    /// request claims is kept only as `said`.
    fn set_via(&self, field: &mut Option<pons_api::via::Via>) {
        use pons_api::via::{ClientKind, Via};
        let client = if self.token.is_peer() {
            ClientKind::Peer
        } else if self.token.purpose.as_deref() == Some(pons_core::remote::PURPOSE_PHONE) {
            ClientKind::Phone
        } else {
            ClientKind::Remote
        };
        let said = field.as_ref().map(|v| v.client).filter(|c| *c != client);
        *field = Some(Via {
            client,
            checked: true,
            said,
            device: Some(self.token.name.clone()),
            token: Some(self.token.id.clone()),
            pid: None,
            program: None,
        });
    }

    /// [`Caller::actor`] for a request's optional actor field.
    fn set_actor(&self, field: &mut Option<String>) -> Result<(), String> {
        *field = Some(self.actor(field.as_deref())?);
        Ok(())
    }

    /// Whether a message from General (`actor`, as kept above) is relayed by
    /// the machine General lives on, whose ponsd checked it before sending
    /// (L117): then this machine doesn't check it again. From any other
    /// caller, General's message is checked here like one sent here, and a
    /// machine being the owner's is never the owner's yes to a message.
    fn relays_general(&self, actor: &str) -> bool {
        self.token.is_peer()
            && is_general_chat(actor)
            && self.token.node.as_deref().is_some_and(|node| {
                pons_core::general_home::read()
                    .ok()
                    .and_then(|file| file.home)
                    .is_some_and(|home| home.node == node)
            })
    }
}

/// `agent:general-chat` or `agent:general-chat@<model>`.
fn is_general_chat(actor: &str) -> bool {
    actor.parse::<pons_core::Actor>().is_ok_and(|a| {
        a.kind == pons_core::ActorKind::Agent && a.name == pons_api::chat::general::GENERAL_AGENT
    })
}

impl Remote {
    async fn route(&self, conn: Conn, req: HttpRequest) -> HttpResponse {
        let method = req.method().clone();
        let path = req.uri().path().to_owned();
        if method == Method::GET && path == "/v1/health" {
            let mut info = pons_api::ping_info();
            info["ok"] = true.into();
            return json_response(StatusCode::OK, &info);
        }
        // Devices (#134): only tailnet peers and this machine, never through
        // a proxy, whatever mode the listener is in.
        let device_route = path.starts_with("/v1/device/") || path == "/v1/devices/join";
        if device_route {
            let forwarded = ["cf-connecting-ip", "x-forwarded-for", "forwarded"]
                .iter()
                .any(|h| req.headers().contains_key(*h));
            if !pons_core::devices::device_peer_allowed(conn.peer, forwarded) {
                log(&format!(
                    "remote: refused {} on {path}: devices are reached only over the tailnet",
                    conn.peer
                ));
                return error(
                    StatusCode::FORBIDDEN,
                    "devices are reached only over the tailnet",
                );
            }
        }
        if method == Method::POST && path == "/v1/devices/join" {
            return self.device_join(conn.peer, req).await;
        }
        if path.starts_with("/v1/peers/") {
            return self.peers(conn, method, &path, req.headers()).await;
        }
        // GitHub can't send a device token: deliveries are authenticated by
        // their HMAC signature instead (see `github::webhook`).
        if method == Method::POST && path == pons_core::github_app::WEBHOOK_PATH {
            let headers = req.headers().clone();
            let body = match Limited::new(req.into_body(), MAX_BODY).collect().await {
                Ok(b) => b.to_bytes(),
                Err(e) => {
                    return error(StatusCode::PAYLOAD_TOO_LARGE, &format!("reading body: {e}"));
                }
            };
            let (status, value) = crate::github::webhook(&headers, body).await;
            return json_response(status, &value);
        }
        let caller = match self.authenticate(conn, req.headers()).await {
            Ok(caller) => caller,
            Err(Denied::TooMany) => {
                return error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many failed authentications; try again in a minute",
                );
            }
            Err(Denied::Unauthorized(why)) => return error(StatusCode::UNAUTHORIZED, &why),
            Err(Denied::Forbidden(why)) => return error(StatusCode::FORBIDDEN, &why),
        };
        // A paired host's token runs checks here (and tells this device
        // when its trunk goes red, #166) and does nothing else; the device
        // endpoints take nothing else.
        if caller.token.is_device_runner() != path.starts_with("/v1/device/") {
            return error(
                StatusCode::FORBIDDEN,
                if caller.token.is_device_runner() {
                    "this token only lets a paired host run checks on this device"
                } else {
                    "only a host that paired this device may use it (pons device join)"
                },
            );
        }
        // The owner's machines (L117) use each other like the app does, which
        // doesn't include pushing to trunk with git.
        if caller.token.is_peer() && path.starts_with("/v1/git/") {
            return error(
                StatusCode::FORBIDDEN,
                "your machines don't use git directly",
            );
        }
        if path.starts_with("/v1/device/") {
            return self.device(&caller, method, &path, req).await;
        }
        match (method, path.as_str()) {
            (Method::GET, "/v1/whoami") => match authorize(&caller, None, Action::Read) {
                Ok(d) => json_response(
                    StatusCode::OK,
                    &json!({
                        "id": caller.token.id,
                        "name": caller.token.name,
                        "scope": caller.token.scope,
                        "principal": caller.principal,
                        "role": d.role,
                        "effective": d.effective,
                    }),
                ),
                Err(response) => response,
            },
            (Method::GET, "/v1/events") => match authorize(&caller, None, Action::Read) {
                Ok(_) => events_stream(caller.token.is_peer().then(|| {
                    let from = crate::peers::source(conn, req.headers());
                    (caller.token.clone(), from)
                })),
                Err(response) => response,
            },
            (Method::POST, "/v1/rpc") => match read_json::<Envelope>(req).await {
                Ok(envelope) => self.rpc(&caller, envelope).await,
                Err(response) => response,
            },
            (method, p) if p.starts_with("/v1/git/") => {
                let p = p.to_owned();
                self.git(&caller, method, &p, req).await
            }
            (Method::POST, p) if p.starts_with("/v1/op/") => {
                let name = p.trim_start_matches("/v1/op/").to_owned();
                match read_json::<Value>(req).await {
                    Ok(args) => self.op(&caller, &name, args).await,
                    Err(response) => response,
                }
            }
            _ => error(StatusCode::NOT_FOUND, "no such endpoint"),
        }
    }

    /// `/v1/peers/*`: one of the owner's machines, known by its tailnet
    /// address (L117).
    async fn peers(
        &self,
        conn: Conn,
        method: Method,
        path: &str,
        headers: &HeaderMap,
    ) -> HttpResponse {
        let client = conn.peer.to_string();
        if self.too_many_failures(&client) {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "too many failed authentications; try again in a minute",
            );
        }
        if self.access.is_some() {
            return error(
                StatusCode::FORBIDDEN,
                "this machine only lets people in through Cloudflare Access",
            );
        }
        let reply = match (method, path) {
            (Method::POST, "/v1/peers/enroll") => crate::peers::enroll(conn, headers).await,
            (Method::GET, "/v1/peers/exclusions") => crate::peers::exclusions(conn, headers).await,
            _ => return error(StatusCode::NOT_FOUND, "no such endpoint"),
        };
        match reply {
            Ok(value) => json_response(StatusCode::OK, &value),
            Err(why) => {
                self.count_failure(&client);
                log(&format!("machines: refused {client} on {path}: {why}"));
                error(StatusCode::FORBIDDEN, &why)
            }
        }
    }

    /// Whether a client failed to authenticate too often lately.
    fn too_many_failures(&self, client: &str) -> bool {
        let mut failures = self.failures.lock().expect("rate limiter poisoned");
        let now = Instant::now();
        failures.retain(|_, (start, _)| now.duration_since(*start) < FAILURE_WINDOW);
        failures
            .get(client)
            .is_some_and(|(_, n)| *n >= MAX_FAILURES)
    }

    fn count_failure(&self, client: &str) {
        let mut failures = self.failures.lock().expect("rate limiter poisoned");
        failures
            .entry(client.to_owned())
            .or_insert((Instant::now(), 0))
            .1 += 1;
    }

    /// `POST /v1/devices/join`: a new device presents a one-time join code
    /// the owner made here (as the bearer) with its URL and token.
    async fn device_join(&self, ip: IpAddr, req: HttpRequest) -> HttpResponse {
        let client = ip.to_string();
        if self.too_many_failures(&client) {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "too many failed authentications; try again in a minute",
            );
        }
        let join_token = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|t| t.trim().to_owned())
            .unwrap_or_default();
        let request = match read_json::<pons_api::devices::JoinRequest>(req).await {
            Ok(r) => r,
            Err(response) => return response,
        };
        let result = blocking(move || pons_api::devices::accept_join(&join_token, request))
            .await
            .and_then(|r| r);
        match result {
            Ok(value) => {
                log(&format!(
                    "devices: {} joined from {client}",
                    value["name"].as_str().unwrap_or("")
                ));
                json_response(StatusCode::OK, &value)
            }
            Err(why) => {
                self.count_failure(&client);
                log(&format!("devices: refused a join from {client}: {why}"));
                error(StatusCode::FORBIDDEN, &why)
            }
        }
    }

    /// The runner endpoints a paired host uses (`/v1/device/*`). The caller
    /// holds a device-runner token; it must also be admin-scoped and its
    /// principal an owner here, so only the owner's own host runs work.
    async fn device(
        &self,
        caller: &Caller,
        method: Method,
        path: &str,
        req: HttpRequest,
    ) -> HttpResponse {
        if caller.token.scope != pons_core::remote::Scope::Admin {
            return error(
                StatusCode::FORBIDDEN,
                "only an owner-scoped host token may run work on this device",
            );
        }
        if let Err(response) = authorize(caller, None, Action::Settings) {
            return response;
        }
        let rest = path.trim_start_matches("/v1/device/");
        match (method, rest) {
            (Method::GET, "info") => {
                json_response(StatusCode::OK, &pons_api::devices::runner_info())
            }
            (Method::POST, "run") => {
                let request = match read_json::<pons_api::devices::RunRequest>(req).await {
                    Ok(r) => r,
                    Err(response) => return response,
                };
                match blocking(move || pons_api::devices::runner_start(request))
                    .await
                    .and_then(|r| r)
                {
                    Ok(job) => {
                        log(&format!("devices: {} started job {job}", caller.token.name));
                        json_response(StatusCode::OK, &json!({ "job": job }))
                    }
                    Err(e) => error(StatusCode::BAD_REQUEST, &e),
                }
            }
            (Method::GET, p) if p.starts_with("jobs/") => {
                let id = p.trim_start_matches("jobs/").to_owned();
                let since = req
                    .uri()
                    .query()
                    .unwrap_or("")
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("since="))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                match pons_api::devices::runner_poll(&id, since) {
                    Ok(view) => json_response(
                        StatusCode::OK,
                        &serde_json::to_value(view).unwrap_or_default(),
                    ),
                    Err(e) => error(StatusCode::NOT_FOUND, &e),
                }
            }
            // #166: the host's trunk went red; tell this machine's app and
            // phones (through the alert inbox and the notification watcher).
            (Method::POST, "alert") => {
                let alert = match read_json::<pons_core::trunk::TrunkAlert>(req).await {
                    Ok(a) => a,
                    Err(response) => return response,
                };
                let from = caller.token.name.clone();
                match blocking(move || pons_api::trunk::receive_alert(alert, &from))
                    .await
                    .and_then(|r| r)
                {
                    Ok(added) => {
                        if added {
                            log(&format!("devices: {} says trunk is red", caller.token.name));
                        }
                        json_response(StatusCode::OK, &json!({ "added": added }))
                    }
                    Err(e) => error(StatusCode::BAD_REQUEST, &e),
                }
            }
            (Method::POST, "leave") => match pons_api::devices::runner_leave(&caller.token.id) {
                Ok(v) => {
                    log(&format!(
                        "devices: {} removed this device",
                        caller.token.name
                    ));
                    json_response(StatusCode::OK, &v)
                }
                Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e),
            },
            (method, p) if p.starts_with("git/") => {
                let p = p.trim_start_matches("git/");
                let Some((key, rest)) = p.split_once('/') else {
                    return error(StatusCode::NOT_FOUND, "no such endpoint");
                };
                let query = req.uri().query().unwrap_or("").to_owned();
                // The host only ever pushes the commit to test.
                if git_service(&method, rest, &query) != Some("git-receive-pack") {
                    return error(
                        StatusCode::NOT_FOUND,
                        "devices only accept pushes of the commit to test",
                    );
                }
                let checkout = match pons_api::devices::runner_repo(key) {
                    Ok(c) => c,
                    Err(e) => return error(StatusCode::BAD_REQUEST, &e),
                };
                let key = key.to_owned();
                match http_backend(
                    req,
                    &method,
                    &query,
                    &checkout.join(".git"),
                    format!("/{rest}"),
                    &caller.token.name,
                    &[("receive.denyCurrentBranch", "ignore")],
                    &key,
                )
                .await
                {
                    Ok((response, _)) => response,
                    Err(response) => response,
                }
            }
            _ => error(StatusCode::NOT_FOUND, "no such endpoint"),
        }
    }

    /// Check the Cloudflare Access assertion (when configured) and the
    /// bearer token, counting failures per client.
    async fn authenticate(&self, conn: Conn, headers: &HeaderMap) -> Result<Caller, Denied> {
        // Behind Cloudflare every request comes from cloudflared on
        // localhost, so key on the client address Cloudflare reports.
        let client = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .unwrap_or_else(|| conn.peer.to_string());
        if self.too_many_failures(&client) {
            return Err(Denied::TooMany);
        }
        let result = self.check_credentials(conn, headers).await;
        if let Ok(caller) = &result {
            self.note_seen(&caller.token.id, &client);
        }
        // A machine with a good token isn't guessing at one.
        if matches!(result, Err(Denied::Unauthorized(_))) {
            self.count_failure(&client);
            log(&format!("remote: refused {client}: authentication failed"));
        }
        result
    }

    /// Record that a token was used, from `client`, at most once a minute
    /// per token (#146). The write happens off the request's path.
    fn note_seen(&self, token_id: &str, client: &str) {
        {
            let mut seen = self.seen.lock().expect("seen map poisoned");
            let now = Instant::now();
            if seen
                .get(token_id)
                .is_some_and(|at| now.duration_since(*at) < SEEN_EVERY)
            {
                return;
            }
            seen.insert(token_id.to_owned(), now);
        }
        let id = token_id.to_owned();
        let seen = pons_core::remote::LastSeen {
            at: unix_now() as i64,
            addr: Some(client.to_owned()),
        };
        tokio::task::spawn_blocking(move || {
            if let Err(e) = pons_core::remote::record_seen(&id, seen) {
                log(&format!("remote: recording last seen: {e}"));
            }
        });
    }

    async fn check_credentials(&self, conn: Conn, headers: &HeaderMap) -> Result<Caller, Denied> {
        let mut email = None;
        if let Some(access) = &self.access {
            let assertion = headers
                .get("cf-access-jwt-assertion")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    Denied::Unauthorized("missing Cloudflare Access assertion".into())
                })?;
            let identity = access
                .verify(assertion, unix_now())
                .await
                .map_err(Denied::Unauthorized)?;
            email = identity.email;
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
        let token = pons_core::remote::find_token(&tokens, presented)
            .cloned()
            .ok_or_else(|| Denied::Unauthorized("invalid or revoked token".into()))?;
        // A machine's token (L117) is good only from that machine, for as
        // long as it's the owner's and may come in.
        if token.is_peer() {
            let from = crate::peers::source(conn, headers);
            match crate::peers::check(&token, from).await {
                Ok(()) => {}
                Err(crate::peers::No::NotThatMachine) => {
                    return Err(Denied::Unauthorized("invalid or revoked token".into()));
                }
                Err(crate::peers::No::Refused(why)) => return Err(Denied::Forbidden(why)),
            }
        }
        let principal = match email {
            Some(email) => Principal::Email(email),
            None => Principal::Token(token.name.clone()),
        };
        Ok(Caller { token, principal })
    }

    async fn rpc(&self, caller: &Caller, mut envelope: Envelope) -> HttpResponse {
        if let Err(why) = pons_core::peers::refuse_remote_repo(&envelope.repo) {
            return error(StatusCode::BAD_REQUEST, &why);
        }
        if matches!(envelope.request, Request::Init { .. }) {
            return error(StatusCode::FORBIDDEN, "init runs only on the host");
        }
        // General reaches the owner's other machines only from the machine it
        // lives on, never relayed through this one (L117).
        if envelope.request.is_elsewhere() {
            return error(
                StatusCode::FORBIDDEN,
                pons_api::machines::elsewhere::NOT_OVER_REMOTE,
            );
        }
        // MCP connections' tools are for runs on this machine (L127): their
        // tokens and servers aren't reached over remote access.
        if envelope.request.is_mcp_connection() {
            return error(
                StatusCode::FORBIDDEN,
                pons_api::mcp_connections::NOT_OVER_REMOTE,
            );
        }
        // Connectors (L143) are the owner's Claude Code and Codex on the
        // host: their sign-in opens the host's browser. So are the cards
        // that ask for one, which only runs on the host raise.
        if envelope.request.is_connector()
            || matches!(
                envelope.request,
                Request::ChatConnectorAsk { .. } | Request::ChatConnectorDecline { .. }
            )
        {
            return error(StatusCode::FORBIDDEN, pons_api::connectors::NOT_OVER_REMOTE);
        }
        // Approval requests come from runs on this machine (`pons mcp`).
        if matches!(
            envelope.request,
            Request::ChatApprovalRequest { .. }
                | Request::ChatApprovalCancel { .. }
                | Request::ChatToolPolicy { .. }
        ) {
            return error(
                StatusCode::FORBIDDEN,
                "approval requests come only from runs on the host",
            );
        }
        // So do requests for a secret (L120): agents on this machine ask,
        // people answer.
        if matches!(envelope.request, Request::ChatSecretAsk { .. }) {
            return error(
                StatusCode::FORBIDDEN,
                "secret requests come only from runs on the host",
            );
        }
        // Every project's approvals at once (L119) are for the owner's app,
        // here or on another of their machines (L117); other remote callers
        // read each repo's, with their role there.
        let waiting = matches!(envelope.request, Request::GeneralWaiting);
        if waiting && !caller.token.is_peer() {
            return error(
                StatusCode::FORBIDDEN,
                "what waits in every project is read on the host; ask each repo",
            );
        }
        // The general chat (L112) is the host's, not a repo's: it is
        // authorized with the caller's host-wide role.
        let general = match pons_api::general_chat_root(&envelope.repo, &envelope.request) {
            Ok(general) => general,
            Err(why) => return error(StatusCode::BAD_REQUEST, &why),
        };
        // It covers General, so it takes the role that General does.
        if waiting && general.is_none() {
            return error(
                StatusCode::BAD_REQUEST,
                "what waits in every project is the general chat's to list",
            );
        }
        let catalog = matches!(envelope.request, Request::ChatThreads { .. });
        if catalog
            && !caller.token.is_peer()
            && caller.token.purpose.as_deref() != Some(pons_core::remote::PURPOSE_PHONE)
        {
            return error(
                StatusCode::FORBIDDEN,
                "conversation access requires an owner device",
            );
        }
        let thread_answer = matches!(
            &envelope.request,
            Request::ChatThreads {
                operation: pons_api::chat::threads::Operation::Answer { .. }
            }
        );
        let thread_stop_worker = matches!(
            &envelope.request,
            Request::ChatThreads {
                operation: pons_api::chat::threads::Operation::StopWorker { .. }
            }
        );
        // Preserve the existing ChatAnswer permission in addition to catalog ownership.
        if thread_answer && let Err(response) = authorize(caller, None, Action::Land) {
            return response;
        }
        let root = if envelope.request.is_daemon_info() || general.is_some() || catalog {
            None
        } else {
            match registered(&envelope.repo) {
                Ok(root) => Some(root),
                Err(response) => return response,
            }
        };
        let decision = match authorize(caller, root.as_deref(), envelope.request.action()) {
            Ok(d) => d,
            Err(response) => return response,
        };
        // An answer given in the general chat is marked where that chat is:
        // its evidence is this computer's General transcript, which a caller
        // over remote access doesn't speak for (decision-sync).
        if matches!(
            envelope.request,
            Request::ChatDecisionMark {
                in_general: true,
                ..
            }
        ) {
            return error(
                StatusCode::FORBIDDEN,
                "an answer given in the general chat is marked by the general chat on its own computer, not over remote access",
            );
        }
        if matches!(envelope.request, Request::ChatHandoffEnd) {
            return error(
                StatusCode::FORBIDDEN,
                "handoff end is local to the calling chat; send that chat a handoff request instead",
            );
        }
        // The main chat starts any agent and lands, so talking to it (or
        // resetting or ending it) needs what starting an unscoped agent
        // needs (maintainer). Choosing which events wake it is the same: they
        // start turns. Deleting a session is a `Land` action.
        let chat_events_change =
            matches!(envelope.request, Request::ChatEvents { .. }) && envelope.request.is_write();
        // A queued exit gives the chat a wrap-up turn: the same as talking
        // to it.
        if (matches!(
            envelope.request,
            Request::ChatSend { .. }
                | Request::ChatReset
                | Request::ChatEnd
                | Request::ExitQueue { .. }
                | Request::GeneralSend { .. }
                | Request::GeneralWatch { .. }
                | Request::ChatDecisionAdd { .. }
                | Request::ChatDecisionWithdraw { .. }
                | Request::ChatDecisionMark { .. }
                | Request::ChatDecisionAnswer { .. }
                | Request::ChatDecisionDismiss { .. }
        ) || chat_events_change)
            && let Err(why) =
                pons_core::permissions::agent_start_allowed(decision.effective, "claude", &[])
        {
            return error(StatusCode::FORBIDDEN, &why);
        }
        // Sending directly or granting a watch permission to message a
        // repo's chat needs the same unscoped-agent permission there as
        // chat_send. A host-wide role must not override a lower repo role.
        let targets = match &envelope.request {
            Request::GeneralSend { repo, .. } => std::slice::from_ref(repo),
            Request::GeneralWatch { repos, .. } => repos.as_slice(),
            _ => &[],
        };
        for repo in targets {
            let target = match pons_api::chat::general::registered(repo) {
                Ok(repo) => PathBuf::from(repo.path),
                Err(why) => return error(StatusCode::BAD_REQUEST, &why),
            };
            let decision = match authorize(caller, Some(&target), Action::AgentStart) {
                Ok(decision) => decision,
                Err(response) => return response,
            };
            if let Err(why) =
                pons_core::permissions::agent_start_allowed(decision.effective, "claude", &[])
            {
                return error(StatusCode::FORBIDDEN, &why);
            }
        }
        // Over remote, attachments are bytes the caller sends, never a path
        // on this machine: a path would let a phone read any file here (#156).
        if let Request::ChatSend { attachments, .. } = &envelope.request
            && names_local_path(attachments)
        {
            return error(StatusCode::BAD_REQUEST, REMOTE_ATTACHMENT_PATH);
        }
        // Answering an approval for a landing that changes protected paths
        // is approving it: that needs `approve` (owner), like `pons approve`.
        if let Request::ChatAnswer { answer } = &envelope.request
            && let Some(chat_root) = root.as_deref().or(general.as_deref())
            && pons_api::chat::approvals::get(chat_root, answer.id)
                .is_some_and(|a| a.category == "protected_paths")
            && let Err(response) = authorize(caller, root.as_deref(), Action::Approve)
        {
            return response;
        }
        // Who acts, through the one conversion ([`Caller::actor`]): an agent
        // (a peer's General too) stays one for every request, so what only a
        // person does refuses it; a person is the authenticated principal (the
        // Access email, else the token's device name), not whoever the client
        // names. Every request that records who acts is listed: none falls
        // through to a default.
        let converted = match &mut envelope.request {
            Request::Approve { actor, .. }
            | Request::LaneNew { actor, .. }
            | Request::Note {
                actor: Some(actor), ..
            }
            | Request::IssueNew { author: actor, .. }
            | Request::IssueComment { author: actor, .. } => {
                caller.actor(Some(actor)).map(|a| *actor = a)
            }
            Request::ChatAnswer {
                answer: pons_api::chat::approvals::ApprovalAnswer { by, .. },
            }
            | Request::ChatDecisionAnswer {
                answer: pons_api::chat::decisions::DecisionAnswer { by, .. },
            }
            | Request::ChatRun { by, .. }
            | Request::ChatMode { by, .. }
            | Request::GeneralWatch { by, .. }
            | Request::ChatDecisionDismiss { by, .. }
            | Request::ChatDecisionAdd { by, .. }
            | Request::ChatDecisionWithdraw { by, .. }
            | Request::ChatDecisionMark { by, .. }
            | Request::ChatUnsend { by, .. }
            | Request::ChatTaskStop { by, .. }
            // Secret requests (L120): filling in, declining and deleting are
            // a person's (`secrets`, checked above), so a peer's General is
            // refused by `chat::secrets` with nothing stored. Asking is
            // refused over remote (above).
            | Request::ChatSecretFill { by, .. }
            | Request::ChatSecretDecline { by, .. }
            | Request::ChatSecretDelete { by, .. }
            | Request::ChatSecretAsk { by, .. }
            | Request::ExitQueue { from: by }
            | Request::GeneralSend { from: by, .. } => caller.set_actor(by),
            // General stays General here too, so this machine's own check
            // applies to it ([`pons_api::chat::general::check_message`])
            // unless the machine General lives on relays it.
            Request::ChatSend {
                from,
                general_relay,
                ..
            } => caller.set_actor(from).map(|()| {
                *general_relay = from.as_deref().is_some_and(|a| caller.relays_general(a));
            }),
            _ => Ok(()),
        };
        if let Err(why) = converted {
            return error(StatusCode::BAD_REQUEST, &why);
        }
        // Which client closes a decision: the token's, never the claim.
        if let Some(via) = envelope.request.via_mut() {
            caller.set_via(via);
        }
        let id = envelope.id;
        let mut result = if let Request::ChatThreads { operation } = envelope.request {
            let owner = self.daemon.clone();
            let runtime = tokio::runtime::Handle::current();
            let device = Caller {
                token: caller.token.clone(),
                principal: caller.principal.clone(),
            };
            tokio::task::spawn_blocking(move || {
                pons_api::chat::threads::dispatch(
                    operation,
                    Some(&|root| owner.ensure_chat_runner(&runtime, root)),
                    Some(&device.human()),
                    &|repo| {
                        authorize(&device, Some(Path::new(repo)), Action::Settings).is_ok()
                            && (!thread_answer
                                || authorize(&device, Some(Path::new(repo)), Action::Land).is_ok())
                            && (!thread_stop_worker
                                || registered(Path::new(repo)).is_ok_and(|root| {
                                    root == Path::new(repo)
                                        && authorize(&device, Some(&root), Action::AgentStart)
                                            .is_ok()
                                }))
                    },
                )
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r)
        } else {
            crate::handle(&self.daemon, envelope).await
        };
        if waiting && let Ok(Value::Array(projects)) = &mut result {
            projects.retain(|p| may_see_waiting(caller, p));
        }
        let reply = match result {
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

    /// git's smart HTTP protocol for one registered repo, through
    /// `git http-backend` (a CGI program that ships with git).
    async fn git(
        &self,
        caller: &Caller,
        method: Method,
        path: &str,
        req: HttpRequest,
    ) -> HttpResponse {
        let rest = path.trim_start_matches("/v1/git/");
        let Some((name, rest)) = rest.split_once('/') else {
            return error(StatusCode::NOT_FOUND, "no such endpoint");
        };
        let name = name.trim_end_matches(".git");
        if pons_api::cloud::check_repo_name(name).is_err() {
            return error(StatusCode::NOT_FOUND, "no such repo");
        }
        let query = req.uri().query().unwrap_or("").to_owned();
        let Some(service) = git_service(&method, rest, &query) else {
            return error(
                StatusCode::NOT_FOUND,
                "only git's smart HTTP protocol is served",
            );
        };
        let root = match registered_by_name(name) {
            Ok(root) => root,
            Err(response) => return response,
        };
        // Fetching reads; pushing moves the host's trunk without its checks
        // or protected-path approvals, so it needs what approving does.
        let action = if service == "git-receive-pack" {
            Action::Approve
        } else {
            Action::Read
        };
        if let Err(response) = authorize(caller, Some(&root), action) {
            return response;
        }
        let (response, ok) = match http_backend(
            req,
            &method,
            &query,
            &root.join(".git"),
            format!("/{rest}"),
            &caller.principal.actor_name(),
            // The host's main checkout may have trunk checked out in git. A
            // push may still move it: Pons adopts trunk moves made with git
            // right after (below), and its working copies are jj's, not
            // git's index.
            &[("receive.denyCurrentBranch", "ignore")],
            name,
        )
        .await
        {
            Ok(r) => r,
            Err(response) => return response,
        };
        // A push may have moved trunk: bring it in now, so the host's lanes
        // and listings see it without waiting for the next request.
        if service == "git-receive-pack" && method == Method::POST && ok {
            let envelope = Envelope {
                id: 0,
                repo: root.clone(),
                request: Request::Adopt,
            };
            if let Err(e) = crate::handle(&self.daemon, envelope).await {
                log(&format!("remote: adopting after push to {name}: {e}"));
            }
            log(&format!(
                "remote: {} pushed to {name}",
                caller.principal.actor_name()
            ));
        }
        response
    }

    async fn op(&self, caller: &Caller, name: &str, args: Value) -> HttpResponse {
        let Some(action) = op_action(name) else {
            return error(StatusCode::NOT_FOUND, &format!("no op named {name:?}"));
        };
        let root = match args.get("repo").and_then(Value::as_str) {
            Some(repo) => match registered(Path::new(repo)) {
                Ok(root) => Some(root),
                Err(response) => return response,
            },
            None => None,
        };
        let decision = match authorize(caller, root.as_deref(), action) {
            Ok(d) => d,
            Err(response) => return response,
        };
        if name.starts_with("push_") {
            return push_op(caller, name, args).await;
        }
        if name.starts_with("paired_device") {
            return device_op(caller, name, args).await;
        }
        // The default approval mode (#144) and the sandbox are the owner's,
        // not a maintainer's like the other agent settings.
        if matches!(name, "agent_config_set" | "agent_config_unset")
            && args
                .get("key")
                .and_then(Value::as_str)
                .is_some_and(pons_core::agent_settings::is_owner_only_key)
            && let Err(response) = authorize(caller, root.as_deref(), Action::Settings)
        {
            return response;
        }
        // A change set spans repos: the caller needs the action in every
        // member repo, so a per-repo role can't be bypassed through a set.
        if let Some(set) = args.get("set").and_then(Value::as_str)
            && let Ok(set) = pons_core::sets::find(set)
        {
            for member in &set.members {
                let member_root = match registered(Path::new(&member.repo)) {
                    Ok(root) => root,
                    Err(response) => return response,
                };
                if let Err(response) = authorize(caller, Some(&member_root), action) {
                    return response;
                }
            }
        }
        // Messaging a lane agent restarts it in its lane: the same check as
        // starting that agent (its kind and the lane's scope).
        if name == "agent_send" {
            let lane = args.get("lane").and_then(Value::as_str).unwrap_or_default();
            let run = root
                .as_deref()
                .and_then(|root| pons_api::agent_list(Some(root)).ok())
                .and_then(|runs| runs.into_iter().find(|r| r.lane == lane || r.id == lane));
            let (agent, scope) = run
                .map(|r| (r.agent, r.scope))
                .unwrap_or_else(|| ("claude".to_owned(), Vec::new()));
            if let Err(why) =
                pons_core::permissions::agent_start_allowed(decision.effective, &agent, &scope)
            {
                return error(StatusCode::FORBIDDEN, &why);
            }
        }
        // Task ops that start agents need what starting those agents needs
        // (their kind and scope); removing with `stop` stops agents.
        if let Some(root) = root.as_deref()
            && let Some((agent, scope)) = task_agent_start(root, name, &args)
            && let Err(why) =
                pons_core::permissions::agent_start_allowed(decision.effective, &agent, &scope)
        {
            return error(StatusCode::FORBIDDEN, &why);
        }
        if name == "task_rm"
            && args.get("stop").and_then(Value::as_bool) == Some(true)
            && let Err(response) = authorize(caller, root.as_deref(), Action::AgentStart)
        {
            return response;
        }
        let mut args = args;
        if name == "agent_start" {
            // Resolve the subscription first (agent settings may pick it),
            // so the permission check sees the agent that will really run.
            let named = ["agent", "subscription"]
                .iter()
                .find_map(|k| args.get(*k).and_then(Value::as_str))
                .filter(|a| !a.is_empty())
                .map(str::to_owned);
            let agent = match named {
                Some(a) => a,
                None => {
                    let request = pons_api::AgentRequest {
                        subscription: None,
                        model: args.get("model").and_then(Value::as_str).map(str::to_owned),
                        effort: None,
                        preset: args
                            .get("preset")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        // A queue step role (tester, ...) runs as a worker.
                        role: args
                            .get("role")
                            .and_then(Value::as_str)
                            .filter(|r| pons_core::agent_settings::ROLES.contains(r))
                            .map(str::to_owned),
                    };
                    // Queued into a lane (#80): resolved as the queue does,
                    // leaving out the lane's running agent.
                    let queued_in = (args.get("queue").and_then(Value::as_bool) == Some(true))
                        .then(|| args.get("lane").and_then(Value::as_str).map(str::to_owned))
                        .flatten();
                    let picked = blocking({
                        let root = root.clone();
                        move || match (root.as_deref(), queued_in) {
                            (Some(root), Some(lane)) => {
                                pons_api::resolve_queued(root, &lane, &request)
                            }
                            (root, _) => pons_api::resolve_agent(root, &request),
                        }
                    })
                    .await
                    .and_then(|r| r);
                    match picked {
                        Ok(choice) => choice.subscription,
                        Err(e) => {
                            return json_response(StatusCode::OK, &json!({ "error": e }));
                        }
                    }
                }
            };
            args["agent"] = agent.clone().into();
            let mut scope: Vec<String> = args
                .get("scope")
                .and_then(|s| serde_json::from_value(s.clone()).ok())
                .unwrap_or_default();
            // Queueing into an existing lane (#80) runs the agent with that
            // lane's scope, not the one passed.
            if args.get("queue").and_then(Value::as_bool) == Some(true)
                && let Some(root) = root.as_deref()
            {
                let lane = args.get("lane").and_then(Value::as_str).unwrap_or_default();
                if let Some(lane_scope) = pons_api::existing_lane_scope(root, lane).await {
                    scope = lane_scope;
                }
            }
            if let Err(why) =
                pons_core::permissions::agent_start_allowed(decision.effective, &agent, &scope)
            {
                return error(StatusCode::FORBIDDEN, &why);
            }
        }
        // Changing a lane's agent queue (#80) is starting (or not starting)
        // agents in it: agent-start on the repo, checked like starting the
        // queued agent in that lane.
        let resume = args.get("resume").and_then(Value::as_bool) == Some(true);
        if name == "agent_unqueue" || (name == "agent_queue" && resume) {
            if name == "agent_queue"
                && let Err(response) = authorize(caller, root.as_deref(), Action::AgentStart)
            {
                return response;
            }
            let lane = args.get("lane").and_then(Value::as_str).unwrap_or_default();
            let (agent, scope) = match root.as_deref() {
                Some(root) => {
                    let item = match args.get("id").and_then(Value::as_str) {
                        Some(id) => pons_api::queued_item(root, lane, id),
                        None => pons_api::agent_queue_items(root, lane).into_iter().next(),
                    };
                    let scope = pons_api::existing_lane_scope(root, lane)
                        .await
                        .unwrap_or_default();
                    (
                        item.map(|i| i.agent).unwrap_or_else(|| "claude".to_owned()),
                        scope,
                    )
                }
                None => ("claude".to_owned(), Vec::new()),
            };
            if let Err(why) =
                pons_core::permissions::agent_start_allowed(decision.effective, &agent, &scope)
            {
                return error(StatusCode::FORBIDDEN, &why);
            }
        }
        let args = if name.starts_with("task_") {
            // The actor is the authenticated caller, unless it relays an agent.
            let mut args = args;
            match caller.actor(args.get("actor").and_then(Value::as_str)) {
                Ok(actor) => args["actor"] = actor.into(),
                Err(why) => return error(StatusCode::BAD_REQUEST, &why),
            }
            args
        } else if name == "agent_send" {
            // The sender is the authenticated caller, unless it relays an agent.
            let mut args = args;
            match caller.actor(args.get("from").and_then(Value::as_str)) {
                Ok(from) => args["from"] = from.into(),
                Err(why) => return error(StatusCode::BAD_REQUEST, &why),
            }
            args
        } else {
            args
        };
        let result = match run_op(name, args).await {
            Ok(Ok(value)) => json!({ "result": value }),
            Ok(Err(e)) => json!({ "error": e }),
            Err(response) => return response,
        };
        json_response(StatusCode::OK, &result)
    }
}

#[derive(Deserialize)]
struct NotifySetArgs {
    kind: String,
    enabled: bool,
}

#[derive(Deserialize)]
struct PushRegisterArgs {
    expo_token: String,
    #[serde(default)]
    platform: Option<String>,
}

/// The push ops act on the calling device token's own registrations only:
/// `push_register {expo_token, platform}` → the device (Expo token masked),
/// `push_unregister {expo_token}` → `{removed}`, `push_devices` → this
/// token's phones, `push_test` → `{sent}`.
async fn push_op(caller: &Caller, name: &str, args: Value) -> HttpResponse {
    let token = caller.token.clone();
    let result: Result<Value, String> = match name {
        "push_register" => {
            let a: PushRegisterArgs = match self::args(args) {
                Ok(a) => a,
                Err(response) => return response,
            };
            blocking(move || {
                pons_core::push::register(&token, &a.expo_token, a.platform.as_deref())
                    .map(|d| json!(pons_core::push::PushDeviceView::from(&d)))
                    .map_err(|e| e.to_string())
            })
            .await
            .and_then(|r| r)
        }
        "push_unregister" => {
            let expo = args
                .get("expo_token")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            blocking(move || {
                pons_core::push::unregister(&expo, Some(&token.id))
                    .map(|removed| json!({ "removed": removed }))
                    .map_err(|e| e.to_string())
            })
            .await
            .and_then(|r| r)
        }
        "push_devices" => blocking(move || {
            pons_core::push::list_devices()
                .map(|devices| {
                    let mine: Vec<_> = devices
                        .iter()
                        .filter(|d| d.token_id == token.id)
                        .map(pons_core::push::PushDeviceView::from)
                        .collect();
                    json!(mine)
                })
                .map_err(|e| e.to_string())
        })
        .await
        .and_then(|r| r),
        "push_test" => crate::push::test(&token.id)
            .await
            .map(|sent| json!({ "sent": sent })),
        _ => return error(StatusCode::NOT_FOUND, &format!("no op named {name:?}")),
    };
    json_response(
        StatusCode::OK,
        &match result {
            Ok(value) => json!({ "result": value }),
            Err(e) => json!({ "error": e }),
        },
    )
}

/// Run `git http-backend` for one request against the repo at
/// `project_root` (its git dir) and turn its output into a response, with
/// whether git succeeded. `config` is passed as `GIT_CONFIG_*` for that
/// process only.
#[allow(clippy::too_many_arguments, clippy::result_large_err)]
async fn http_backend(
    req: HttpRequest,
    method: &Method,
    query: &str,
    project_root: &Path,
    path_info: String,
    user: &str,
    config: &[(&str, &str)],
    label: &str,
) -> Result<(HttpResponse, bool), HttpResponse> {
    let header = |name: &str| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let content_type = header("content-type");
    let encoding = header("content-encoding");
    let protocol = header("git-protocol");
    let body = match Limited::new(req.into_body(), MAX_GIT_BODY).collect().await {
        Ok(b) => b.to_bytes(),
        Err(e) => {
            return Err(error(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!("reading body: {e}"),
            ));
        }
    };
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(pons_platform::git::args())
        .arg("http-backend")
        .env("GIT_PROJECT_ROOT", project_root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("PATH_INFO", path_info)
        .env("REQUEST_METHOD", method.as_str())
        .env("QUERY_STRING", query)
        .env("CONTENT_TYPE", &content_type)
        .env("CONTENT_LENGTH", body.len().to_string())
        .env("REMOTE_USER", user)
        .env("REMOTE_ADDR", "127.0.0.1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd.env("GIT_CONFIG_COUNT", config.len().to_string());
    for (i, (k, v)) in config.iter().enumerate() {
        cmd.env(format!("GIT_CONFIG_KEY_{i}"), k)
            .env(format!("GIT_CONFIG_VALUE_{i}"), v);
    }
    if !encoding.is_empty() {
        cmd.env("HTTP_CONTENT_ENCODING", &encoding);
    }
    if !protocol.is_empty() {
        cmd.env("GIT_PROTOCOL", &protocol);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return Err(error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("running git http-backend: {e}"),
            ));
        }
    };
    let mut stdin = child.stdin.take().expect("piped stdin");
    let writer = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        let _ = stdin.write_all(&body).await;
    });
    let output = match child.wait_with_output().await {
        Ok(output) => output,
        Err(e) => {
            return Err(error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("git http-backend: {e}"),
            ));
        }
    };
    let _ = writer.await;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.trim().is_empty() {
        log(&format!("remote: git {label}: {}", stderr.trim()));
    }
    Ok((cgi_response(&output.stdout), output.status.success()))
}

#[derive(Deserialize)]
struct DeviceArgs {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

/// Paired devices over HTTP (#146): `paired_devices` → every device for a caller
/// who may manage tokens, else only its own row; `paired_device_rename {id,
/// name}`, `paired_device_remove {id}` on itself, or on any device with `tokens`;
/// `paired_device_scope {id, scope}` needs `tokens`. Rows never carry hashes.
/// Creating tokens stays host-only.
async fn device_op(caller: &Caller, name: &str, args: Value) -> HttpResponse {
    let may_manage = authorize(caller, None, Action::Tokens).is_ok();
    let me = caller.token.id.clone();
    let result: Result<Value, String> = match name {
        "paired_devices" => blocking(move || {
            pons_api::paired_devices::list(false, Some(&me)).map(|rows| {
                let rows: Vec<_> = rows
                    .into_iter()
                    .filter(|d| may_manage || d.this_device)
                    .collect();
                json!({ "devices": rows, "can_manage": may_manage })
            })
        })
        .await
        .and_then(|r| r),
        "paired_device_rename" | "paired_device_remove" | "paired_device_scope" => {
            let a: DeviceArgs = match self::args(args) {
                Ok(a) => a,
                Err(response) => return response,
            };
            let target = match blocking({
                let id = a.id.clone();
                move || pons_api::paired_devices::get(&id, false)
            })
            .await
            .and_then(|r| r)
            {
                Ok(d) => d,
                Err(e) => return json_response(StatusCode::OK, &json!({ "error": e })),
            };
            if target.id != me && !may_manage {
                return error(
                    StatusCode::FORBIDDEN,
                    "only the owner (an admin token) may change other devices",
                );
            }
            let name = name.to_owned();
            blocking(move || match name.as_str() {
                "paired_device_rename" => pons_api::paired_devices::rename(
                    &target.id,
                    a.name.as_deref().unwrap_or_default(),
                    false,
                )
                .map(|d| json!(d)),
                "paired_device_scope" => {
                    let scope = a
                        .scope
                        .as_deref()
                        .unwrap_or_default()
                        .parse()
                        .map_err(|e: pons_core::ParseError| e.0)?;
                    pons_api::paired_devices::set_scope(&target.id, scope, false).map(|d| json!(d))
                }
                _ => pons_api::paired_devices::remove(&target.id).map(|r| json!(r)),
            })
            .await
            .and_then(|r| r)
        }
        _ => return error(StatusCode::NOT_FOUND, &format!("no op named {name:?}")),
    };
    json_response(
        StatusCode::OK,
        &match result {
            Ok(value) => json!({ "result": value }),
            Err(e) => json!({ "error": e }),
        },
    )
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

const REMOTE_ATTACHMENT_PATH: &str =
    "attachments sent from another device must carry their bytes (data), not a path";

/// Whether any attachment names a file by path on this machine.
fn names_local_path(attachments: &[pons_api::chat::AttachmentInput]) -> bool {
    attachments
        .iter()
        .any(|a| a.path.as_deref().is_some_and(|p| !p.is_empty()))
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
    pons_core::peers::refuse_remote_repo(path)
        .map_err(|why| error(StatusCode::BAD_REQUEST, &why))?;
    let not_found = || {
        error(
            StatusCode::FORBIDDEN,
            "not a registered repo on this host (see `pons repos add`)",
        )
    };
    let root = pons_engine::find_root(path).map_err(|_| not_found())?;
    let canonical =
        |p: &Path| pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_owned());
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

fn op_action(name: &str) -> Option<Action> {
    match name {
        "repos" | "agents" | "agent_log" | "agent_chat_log" | "agent_queue" | "sets"
        | "set_status" | "previews" | "preview_status" | "preview_logs" | "agent_options"
        | "tasks" | "task_status" => Some(Action::Read),
        // A phone turning pushes on or off for itself (#26). Pushes say no
        // more than `/v1/events` does, so any caller who may read may.
        "push_register" | "push_unregister" | "push_devices" | "push_test" => Some(Action::Read),
        // Paired devices (#146): any device may list, rename or remove
        // itself; other devices and changing access need `tokens` (owner,
        // admin scope), checked in `device_op`.
        "paired_devices" | "paired_device_rename" | "paired_device_remove" => Some(Action::Read),
        "paired_device_scope" => Some(Action::Tokens),
        // `pons notify` switches (which notifications and pushes go out):
        // reading is a viewer's, changing them is a setting (owner).
        "notify_list" => Some(Action::Read),
        "notify_set" => Some(Action::Settings),
        // The owner's devices and their runs (#134): read only. Pairing,
        // removing, labels and routing are host-only, like tokens.
        "devices" => Some(Action::Read),
        "agent_start" | "agent_stop" | "agent_send" | "agent_unqueue" => Some(Action::AgentStart),
        // Creating a root task makes at most a lane; splitting, steps and
        // retries start agents; landing a task lands; forgetting one is a
        // write (stopping its agents is checked separately).
        "task_new" | "task_rm" => Some(Action::Write),
        "task_split" | "task_step" | "task_retry" => Some(Action::AgentStart),
        "task_land" => Some(Action::Land),
        // A preview runs the lane's code (and any command) in a shell, so
        // starting one is a maintainer action like running checks; stopping
        // one only ends a process.
        "test" | "land_tested" | "set_land" | "preview_start" => Some(Action::Land),
        "preview_stop" => Some(Action::Write),
        // Agent settings decide what agents run on and cost: maintainer.
        "agent_config_set" | "agent_config_unset" => Some(Action::Land),
        // Git accounts hold credentials: listing them (never tokens) is a
        // read, managing them is an owner's, like secrets. Assigning one to
        // a repo is the `Account` request (settings, also owner).
        "accounts" => Some(Action::Read),
        "account_default" | "account_remove" => Some(Action::Secrets),
        // Cloning a new repo onto the host is a host setting (owner).
        "repo_clone" => Some(Action::Settings),
        // The GitHub App (#135): status and installations are reads (no
        // secrets in either). Creating, removing and trusting senders are
        // host-only, so they're not ops at all.
        "github_app_status" | "github_app_installations" => Some(Action::Read),
        _ => None,
    }
}

/// Whether a caller may see what waits in a project (one of
/// `Request::GeneralWaiting`'s), with their role there.
fn may_see_waiting(caller: &Caller, project: &Value) -> bool {
    match project["repo"].as_str() {
        // Checked with the request.
        Some(pons_api::chat::general::GENERAL_ID) => true,
        Some(path) => registered(Path::new(path))
            .is_ok_and(|root| authorize(caller, Some(&root), Action::Read).is_ok()),
        None => false,
    }
}

/// Check the caller's permission for `action` in `root` (None: not about
/// one repo) against `~/.pons/permissions.toml`, re-read every time so edits
/// apply at once. An unreadable file refuses everything (fail closed).
#[allow(clippy::result_large_err)]
fn authorize(
    caller: &Caller,
    root: Option<&Path>,
    action: Action,
) -> Result<Decision, HttpResponse> {
    let perms = pons_core::permissions::read_permissions().map_err(|e| {
        log(&format!("remote: reading permissions: {e}"));
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "permissions file unreadable; refusing everything until it's fixed",
        )
    })?;
    let decision = perms.decide(&caller.principal, Some(caller.token.scope), root, action);
    if decision.allowed {
        Ok(decision)
    } else {
        Err(error(StatusCode::FORBIDDEN, &decision.refusal()))
    }
}

#[derive(Deserialize)]
struct AccountDefaultArgs {
    /// `None` clears the default.
    #[serde(default)]
    id: Option<String>,
}

#[derive(Deserialize)]
struct AccountIdArgs {
    id: String,
}

#[derive(Deserialize)]
struct RepoLane {
    repo: PathBuf,
    lane: String,
}

#[derive(Deserialize)]
struct SetArgs {
    set: String,
    #[serde(default)]
    publish: Option<bool>,
}

/// A change set whose every member is a registered repo (remote callers
/// can't reach other paths through a set either).
#[allow(clippy::result_large_err)]
fn registered_set(set: &str) -> Result<Result<String, String>, HttpResponse> {
    let set = match pons_core::sets::find(set) {
        Ok(set) => set,
        Err(e) => return Ok(Err(e)),
    };
    for member in &set.members {
        registered(Path::new(&member.repo))?;
    }
    Ok(Ok(set.id))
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
struct AgentSendArgs {
    repo: PathBuf,
    lane: String,
    message: String,
    #[serde(default)]
    from: Option<String>,
}

#[derive(Deserialize)]
struct AgentChatLogArgs {
    repo: PathBuf,
    lane: String,
    #[serde(default)]
    since: Option<u64>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    wait_ms: Option<u64>,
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
    #[serde(default)]
    subscription: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    role: Option<String>,
    /// Path globs the agent's lane may change (empty: anything).
    #[serde(default)]
    scope: Vec<String>,
    #[serde(default)]
    exclusive: bool,
    /// Queue behind the lane's running agent (#80).
    #[serde(default)]
    queue: bool,
    #[serde(default)]
    tier: Option<String>,
    #[serde(default)]
    continue_on_failure: bool,
}

#[derive(Deserialize)]
struct AgentQueueArgs {
    repo: PathBuf,
    lane: String,
    #[serde(default)]
    resume: bool,
}

#[derive(Deserialize)]
struct AgentUnqueueArgs {
    repo: PathBuf,
    lane: String,
    id: String,
}

#[derive(Deserialize)]
struct AgentConfigArgs {
    key: String,
    #[serde(default)]
    value: Option<String>,
    /// With `here`: change this repo's override instead of the global file.
    #[serde(default)]
    repo: Option<PathBuf>,
    #[serde(default)]
    here: bool,
}

#[derive(Deserialize)]
struct RepoArgs {
    repo: PathBuf,
}

/// A task op's arguments: the repo, the task, who is asking (`actor`, set
/// to the authenticated caller; `from_lane` when relaying a lane agent,
/// which only narrows what's allowed), and the op's own fields in `rest`.
#[derive(Deserialize)]
struct TaskOpArgs {
    repo: PathBuf,
    task: String,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    from_lane: Option<String>,
    #[serde(flatten)]
    rest: Value,
}

impl TaskOpArgs {
    fn caller(&self) -> pons_api::TaskCaller {
        pons_api::TaskCaller {
            actor: self.actor.clone().filter(|a| !a.is_empty()),
            from_lane: self.from_lane.clone(),
        }
    }
}

#[derive(Deserialize)]
struct TaskNewArgs {
    repo: PathBuf,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    from_lane: Option<String>,
    #[serde(flatten)]
    options: pons_api::TaskNewOptions,
}

impl TaskNewArgs {
    fn caller(&self) -> pons_api::TaskCaller {
        pons_api::TaskCaller {
            actor: self.actor.clone().filter(|a| !a.is_empty()),
            from_lane: self.from_lane.clone(),
        }
    }
}

#[derive(Deserialize)]
struct RepoCloneArgs {
    url: String,
    /// The repo's name on the host (and at `/v1/git/<name>`); default: the
    /// folder name git would pick.
    #[serde(default)]
    name: Option<String>,
}

/// Clone a git URL into the host's repos folder (`repos_dir` in
/// remote.toml, else `$PONS_REPOS_DIR`, else `~/repos`), start Pons there
/// and register it under its name. Names are unique on a host, since they
/// address repos at `/v1/git/<name>`.
async fn repo_clone_on_host(a: RepoCloneArgs) -> Result<Value, String> {
    let name = match a.name.filter(|n| !n.trim().is_empty()) {
        Some(n) => n,
        None => pons_api::clone_dir_name(&a.url)
            .ok_or_else(|| format!("can't tell a name from {}; pass name", a.url))?,
    };
    pons_api::cloud::check_repo_name(&name)?;
    // Only network URLs: a remote caller must not make the host copy
    // arbitrary local paths into a repo it can then read.
    let url = a.url.trim();
    let network = ["https://", "ssh://", "git@", "git://"]
        .iter()
        .any(|p| url.starts_with(p));
    if !network {
        return Err("give an https://, ssh:// or git@ URL to clone".into());
    }
    if pons_core::registry::list()
        .map_err(|e| e.to_string())?
        .iter()
        .any(|r| r.name == name)
    {
        return Err(format!("a repo named {name:?} is already on this host"));
    }
    let dir = pons_core::remote::read_config()
        .map_err(|e| e.to_string())?
        .repos_dir();
    let dest = dir.join(&name);
    let mut info = pons_api::repo_clone(url, &dest).await?;
    // Register under the requested name (init registered the folder name).
    let entry = pons_api::repo_add(&dest, Some(&name))?;
    info["name"] = entry.name.into();
    Ok(info)
}

/// The registered repo named `name` (exactly one).
#[allow(clippy::result_large_err)]
fn registered_by_name(name: &str) -> Result<PathBuf, HttpResponse> {
    let repos = pons_core::registry::list()
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))?;
    let matches: Vec<_> = repos.iter().filter(|r| r.name == name).collect();
    match matches.as_slice() {
        [one] => registered(Path::new(&one.path)),
        [] => Err(error(
            StatusCode::NOT_FOUND,
            &format!("no repo named {name:?} on this host"),
        )),
        _ => Err(error(
            StatusCode::CONFLICT,
            &format!(
                "several repos are named {name:?} on this host; rename one (pons repos add --name)"
            ),
        )),
    }
}

/// Largest git request body (a pushed pack).
const MAX_GIT_BODY: usize = 1 << 30;

/// Which git service a smart-HTTP request is for, from its path and query.
/// None: not a smart-HTTP request (dumb HTTP isn't served).
fn git_service(method: &Method, rest: &str, query: &str) -> Option<&'static str> {
    let service = |s: &str| match s {
        "git-upload-pack" => Some("git-upload-pack"),
        "git-receive-pack" => Some("git-receive-pack"),
        _ => None,
    };
    match (method, rest) {
        (&Method::GET, "info/refs") => query
            .split('&')
            .find_map(|kv| kv.strip_prefix("service="))
            .and_then(service),
        (&Method::POST, s) => service(s),
        _ => None,
    }
}

#[derive(Deserialize)]
struct PreviewStartArgs {
    repo: PathBuf,
    lane: String,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

/// For a task op that starts agents: the agent kind and the scope its
/// lanes get (empty: unrestricted), for `agent_start_allowed`. Marking a
/// task (`task_step` with `mark`) starts nothing.
fn task_agent_start(root: &Path, name: &str, args: &Value) -> Option<(String, Vec<String>)> {
    let strings = |v: Option<&Value>| -> Vec<String> {
        v.and_then(|s| serde_json::from_value(s.clone()).ok())
            .unwrap_or_default()
    };
    let task = args.get("task").and_then(Value::as_str).unwrap_or_default();
    let stored = pons_api::task_get(root, task).ok();
    let named = args
        .get("agent")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| stored.as_ref().and_then(|t| t.agent.clone()))
        .filter(|a| !a.trim().is_empty());
    // No agent named: the agent settings (#90) pick it, as the task op will,
    // for each role it starts (a split may start coordinators and workers).
    let agent = named.unwrap_or_else(|| {
        let model = args
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| stored.as_ref().and_then(|t| t.model.clone()));
        let retrying_coordinator = name == "task_retry"
            && stored
                .as_ref()
                .is_some_and(|t| t.kind == pons_api::TaskKind::Coordinator);
        let mut roles = vec![if retrying_coordinator {
            "coordinator"
        } else {
            "worker"
        }];
        if name == "task_split"
            && args
                .get("tasks")
                .and_then(Value::as_array)
                .is_some_and(|t| t.iter().any(|s| s.get("coordinator") == Some(&json!(true))))
        {
            roles.push("coordinator");
        }
        let picked: Vec<String> = roles
            .into_iter()
            .map(|role| {
                let request = pons_api::AgentRequest {
                    subscription: None,
                    model: model.clone(),
                    effort: None,
                    preset: None,
                    role: Some(role.to_owned()),
                };
                // Unresolvable: no agent a contributor may start.
                pons_api::resolve_agent(Some(root), &request)
                    .map(|c| c.subscription)
                    .unwrap_or_default()
            })
            .collect();
        picked
            .iter()
            .find(|a| a.as_str() != "claude")
            .cloned()
            .unwrap_or_else(|| "claude".to_owned())
    });
    let task_scope = stored.map(|t| t.scope).unwrap_or_default();
    match name {
        "task_split" => {
            // The widest sub-task decides: one without its own scope gets
            // the parent's.
            let mut scope = Vec::new();
            for sub in args
                .get("tasks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let own = strings(sub.get("scope"));
                let effective = if own.is_empty() {
                    task_scope.clone()
                } else {
                    own
                };
                if effective.is_empty() {
                    return Some((agent, Vec::new()));
                }
                scope.extend(effective);
            }
            Some((agent, scope))
        }
        "task_retry" => Some((agent, task_scope)),
        "task_step" if args.get("mark").is_none_or(Value::is_null) => Some((agent, task_scope)),
        _ => None,
    }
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
        "devices" => blocking(|| to_json(pons_api::devices::device_list(false)))
            .await
            .and_then(|r| r),
        "github_app_status" => to_json(pons_api::github_app_status()),
        "github_app_installations" => to_json(
            tokio::task::spawn_blocking(pons_api::github_app_installations)
                .await
                .unwrap_or_else(|e| Err(e.to_string())),
        ),
        "accounts" => to_json(pons_api::account_list()),
        "account_default" => {
            let a: AccountDefaultArgs = args(value)?;
            to_json(
                pons_api::account_default(a.id.as_deref())
                    .map(|default| json!({ "default": default })),
            )
        }
        "account_remove" => {
            let a: AccountIdArgs = args(value)?;
            to_json(pons_api::account_remove(&a.id).map(|removed| json!({ "removed": removed })))
        }
        "repo_clone" => {
            let a: RepoCloneArgs = args(value)?;
            repo_clone_on_host(a).await
        }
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
        "agent_send" => {
            let a: AgentSendArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options = pons_api::AgentSendOptions {
                text: a.message,
                from: a.from.filter(|f| !f.is_empty()),
                from_lane: None,
                ..Default::default()
            };
            to_json(pons_api::agent_send(&root, &a.lane, &options).await)
        }
        "agent_chat_log" => {
            let a: AgentChatLogArgs = args(value)?;
            let root = registered(&a.repo)?;
            let wait = a
                .wait_ms
                .map(|ms| Duration::from_millis(ms.min(pons_api::AGENT_CHAT_MAX_WAIT_MS)));
            to_json(pons_api::agent_chat_log(&root, &a.lane, a.since, a.limit, wait).await)
        }
        "agent_stop" => {
            let a: RepoLane = args(value)?;
            let root = registered(&a.repo)?;
            blocking(move || to_json(pons_api::agent_stop(&root, &a.lane)))
                .await
                .and_then(|r| r)
        }
        "previews" => {
            let a: AgentsArgs = args(value)?;
            let root = a.repo.as_deref().map(registered).transpose()?;
            blocking(move || to_json(pons_api::preview_list(root.as_deref())))
                .await
                .and_then(|r| r)
        }
        "preview_status" => {
            let a: RepoLane = args(value)?;
            let root = registered(&a.repo)?;
            to_json(pons_api::preview_status(&root, &a.lane).await)
        }
        "preview_logs" => {
            let a: AgentLogArgs = args(value)?;
            let root = registered(&a.repo)?;
            let max = a.kb.unwrap_or(64) * 1024;
            blocking(move || to_json(pons_api::preview_logs(&root, &a.lane, max)))
                .await
                .and_then(|r| r)
        }
        "preview_start" => {
            let a: PreviewStartArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options = pons_api::PreviewOptions {
                lane: a.lane,
                command: a.command,
                timeout_secs: a.timeout_secs,
            };
            to_json(pons_api::preview_start(&root, &options).await)
        }
        "preview_stop" => {
            let a: RepoLane = args(value)?;
            let root = registered(&a.repo)?;
            blocking(move || to_json(pons_api::preview_stop(&root, &a.lane)))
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
        "notify_list" => to_json(pons_api::notify_list()),
        "notify_set" => {
            let a: NotifySetArgs = args(value)?;
            to_json(pons_api::notify_set(&a.kind, a.enabled))
        }
        "sets" => to_json(pons_api::set_list()),
        "set_status" => {
            let a: SetArgs = args(value)?;
            match registered_set(&a.set)? {
                Ok(id) => to_json(pons_api::set_status(&id).await),
                Err(e) => Err(e),
            }
        }
        "set_land" => {
            let a: SetArgs = args(value)?;
            match registered_set(&a.set)? {
                Ok(id) => {
                    let options = pons_api::SetLandOptions {
                        publish: a.publish.unwrap_or(true),
                    };
                    to_json(pons_api::set_land(&id, &options).await)
                }
                Err(e) => Err(e),
            }
        }
        "agent_queue" => {
            let a: AgentQueueArgs = args(value)?;
            let root = registered(&a.repo)?;
            to_json(pons_api::agent_queue(&root, &a.lane, a.resume).await)
        }
        "agent_unqueue" => {
            let a: AgentUnqueueArgs = args(value)?;
            let root = registered(&a.repo)?;
            blocking(move || to_json(pons_api::agent_unqueue(&root, &a.lane, &a.id)))
                .await
                .and_then(|r| r)
        }
        "agent_start" if value.get("queue").and_then(Value::as_bool) == Some(true) => {
            let a: AgentStartArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options = pons_api::AgentStartOptions {
                lane: a.lane,
                task: a.task,
                agent: a.agent.unwrap_or_default(),
                model: a.model,
                scope: a.scope,
                exclusive: a.exclusive,
                issue: None,
                subscription: a.subscription,
                effort: a.effort,
                preset: a.preset,
                role: a.role,
                tier: a.tier,
                queue: a.queue,
                continue_on_failure: a.continue_on_failure,
                // The owner's, on the machine the agent runs on.
                without_sandbox: false,
            };
            to_json(pons_api::agent_start_queued(&root, &options).await)
        }
        "tasks" => {
            let a: RepoArgs = args(value)?;
            let root = registered(&a.repo)?;
            to_json(pons_api::task_tree(&root).await)
        }
        "task_status" => {
            let a: TaskOpArgs = args(value)?;
            let root = registered(&a.repo)?;
            to_json(pons_api::task_status(&root, &a.task).await)
        }
        "task_new" => {
            let a: TaskNewArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options = pons_api::TaskNewOptions {
                caller: a.caller(),
                ..a.options
            };
            to_json(pons_api::task_new(&root, &options).await)
        }
        "task_split" => {
            let a: TaskOpArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options: pons_api::TaskSplitOptions = args(a.rest.clone())?;
            let options = pons_api::TaskSplitOptions {
                caller: a.caller(),
                ..options
            };
            to_json(pons_api::task_split(&root, &a.task, &options).await)
        }
        "task_step" => {
            let a: TaskOpArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options: pons_api::TaskStepOptions = args(a.rest.clone())?;
            let options = pons_api::TaskStepOptions {
                caller: a.caller(),
                ..options
            };
            to_json(pons_api::task_step(&root, &a.task, &options).await)
        }
        "task_retry" => {
            let a: TaskOpArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options: pons_api::TaskRetryOptions = args(a.rest.clone())?;
            let options = pons_api::TaskRetryOptions {
                caller: a.caller(),
                ..options
            };
            to_json(pons_api::task_retry(&root, &a.task, &options).await)
        }
        "task_land" => {
            let a: TaskOpArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options = pons_api::TaskLandOptions {
                publish: a
                    .rest
                    .get("publish")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                caller: a.caller(),
            };
            to_json(pons_api::task_land(&root, &a.task, &options).await)
        }
        "task_rm" => {
            let a: TaskOpArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options = pons_api::TaskRemoveOptions {
                stop: a.rest.get("stop").and_then(Value::as_bool).unwrap_or(false),
                caller: a.caller(),
            };
            to_json(pons_api::task_rm(&root, &a.task, &options).await)
        }
        "agent_start" => {
            let a: AgentStartArgs = args(value)?;
            let root = registered(&a.repo)?;
            let options = pons_api::AgentStartOptions {
                lane: a.lane,
                task: a.task,
                agent: a.agent.unwrap_or_default(),
                model: a.model,
                scope: a.scope,
                exclusive: a.exclusive,
                issue: None,
                subscription: a.subscription,
                effort: a.effort,
                preset: a.preset,
                role: a.role,
                tier: a.tier,
                queue: false,
                continue_on_failure: a.continue_on_failure,
                // The owner's, on the machine the agent runs on.
                without_sandbox: false,
            };
            to_json(pons_api::agent_start_with(&root, &options).await)
        }
        "agent_options" => {
            let a: AgentsArgs = args(value)?;
            let root = a.repo.as_deref().map(registered).transpose()?;
            blocking(move || to_json(pons_api::agent_options(root.as_deref())))
                .await
                .and_then(|r| r)
        }
        "agent_config_set" | "agent_config_unset" => {
            let a: AgentConfigArgs = args(value)?;
            let root = match (&a.repo, a.here) {
                (Some(repo), true) => Some(registered(repo)?),
                (None, true) => {
                    return Err(error(StatusCode::BAD_REQUEST, "`here` needs `repo`"));
                }
                _ => None,
            };
            let unset = name == "agent_config_unset";
            blocking(move || {
                to_json(if unset {
                    pons_api::agent_config_unset(root.as_deref(), &a.key)
                } else {
                    pons_api::agent_config_set(
                        root.as_deref(),
                        &a.key,
                        a.value.as_deref().unwrap_or_default(),
                    )
                })
            })
            .await
            .and_then(|r| r)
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
/// comment every 15 seconds so proxies keep the connection open. One of the
/// owner's machines (`peer`: its token and where it's connected from) is
/// checked again before each event and each comment, which then come more
/// often: the stream ends when it may not come in any more.
fn events_stream(
    peer: Option<(TokenRecord, Result<crate::peers::Source, String>)>,
) -> HttpResponse {
    let rx = events::subscribe();
    let every = Duration::from_secs(if peer.is_some() { 5 } else { 15 });
    let mut heartbeat = tokio::time::interval(every);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let start = (rx, heartbeat, peer);
    let stream = futures::stream::unfold(start, |(mut rx, mut heartbeat, peer)| async move {
        let text = tokio::select! {
            event = rx.recv() => match event {
                Ok(event) => format!("data: {event}\n\n"),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => format!(": dropped {n} events\n\n"),
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            },
            _ = heartbeat.tick() => ": keep-alive\n\n".to_owned(),
        };
        if let Some((token, from)) = &peer
            && !crate::peers::still_in(token, from).await
        {
            return None;
        }
        Some((
            Ok::<_, Infallible>(Frame::data(Bytes::from(text))),
            (rx, heartbeat, peer),
        ))
    });
    hyper::Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/event-stream")
        .header(CACHE_CONTROL, "no-cache")
        .body(StreamBody::new(stream).boxed_unsync())
        .expect("valid response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_provenance_comes_from_the_authenticated_token() {
        use pons_api::via::{ClientKind, Via};
        for (purpose, expected) in [
            (Some(pons_core::remote::PURPOSE_PHONE), ClientKind::Phone),
            (Some(pons_core::remote::PURPOSE_PEER), ClientKind::Peer),
            (None, ClientKind::Remote),
        ] {
            let caller = Caller {
                token: TokenRecord {
                    id: "device-id".into(),
                    name: "paired device".into(),
                    scope: pons_core::remote::Scope::Write,
                    hash: String::new(),
                    created_at: 0,
                    purpose: purpose.map(str::to_owned),
                    node: Some("node-id".into()),
                },
                principal: Principal::Token("paired device".into()),
            };
            for supplied in [
                None,
                Some(Via {
                    client: ClientKind::Desktop,
                    checked: true,
                    said: Some(ClientKind::Phone),
                    device: Some("supplied device".into()),
                    token: Some("supplied token".into()),
                    pid: Some(42),
                    program: Some("supplied program".into()),
                }),
            ] {
                let said = supplied.as_ref().map(|v| v.client);
                let mut recorded = supplied;
                caller.set_via(&mut recorded);
                assert_eq!(
                    recorded,
                    Some(Via {
                        client: expected,
                        checked: true,
                        said,
                        device: Some("paired device".into()),
                        token: Some("device-id".into()),
                        pid: None,
                        program: None,
                    })
                );
            }
        }
    }

    #[test]
    fn a_claimed_agent_is_never_made_the_owner() {
        let mut caller = Caller {
            token: TokenRecord {
                id: "1".into(),
                name: "macbook".into(),
                scope: pons_core::remote::Scope::Admin,
                hash: String::new(),
                created_at: 0,
                purpose: Some(pons_core::remote::PURPOSE_PEER.into()),
                node: Some("nBook".into()),
            },
            principal: Principal::Token("macbook".into()),
        };
        // From a peer machine, a phone or a cloud token alike: an agent (a
        // peer's General included) keeps its name, a person is the
        // authenticated principal, and nonsense is refused (L117).
        for purpose in [Some(pons_core::remote::PURPOSE_PEER.into()), None] {
            caller.token.purpose = purpose;
            for (claimed, recorded) in [
                (None, "human:macbook"),
                (Some(""), "human:macbook"),
                (Some("  "), "human:macbook"),
                (Some("human:someone-else"), "human:macbook"),
                (Some("human:general-chat"), "human:macbook"),
                (Some("agent:general-chat"), "agent:general-chat"),
                (Some("agent:general-chat@opus"), "agent:general-chat@opus"),
                (Some(" agent:general-chat "), "agent:general-chat"),
                (Some("agent:general-chatty"), "agent:general-chatty"),
                (Some("agent:someone-else@m"), "agent:someone-else@m"),
            ] {
                assert_eq!(
                    caller.actor(claimed).as_deref(),
                    Ok(recorded),
                    "{claimed:?}"
                );
            }
            for claimed in ["agent:", "Agent:general-chat", "general-chat", "robot:x"] {
                assert!(caller.actor(Some(claimed)).is_err(), "{claimed}");
            }
        }
    }

    #[test]
    fn git_services() {
        assert_eq!(
            git_service(&Method::GET, "info/refs", "service=git-upload-pack"),
            Some("git-upload-pack")
        );
        assert_eq!(
            git_service(&Method::GET, "info/refs", "service=git-receive-pack"),
            Some("git-receive-pack")
        );
        assert_eq!(
            git_service(&Method::POST, "git-upload-pack", ""),
            Some("git-upload-pack")
        );
        assert_eq!(git_service(&Method::GET, "info/refs", ""), None);
        assert_eq!(git_service(&Method::GET, "HEAD", ""), None);
        assert_eq!(git_service(&Method::GET, "objects/ab/cdef", ""), None);
        assert_eq!(
            git_service(&Method::GET, "info/refs", "service=git-shell"),
            None
        );
    }

    #[test]
    fn cgi_output() {
        let r = cgi_response(b"Status: 403 Forbidden\r\nContent-Type: text/plain\r\n\r\nno");
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        assert_eq!(r.headers()[CONTENT_TYPE], "text/plain");
        let r = cgi_response(b"Content-Type: application/x-git-upload-pack-advertisement\n\nbody");
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(
            cgi_response(b"garbage").status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn remote_attachments_cant_name_paths() {
        use pons_api::chat::AttachmentInput;
        let data = AttachmentInput {
            name: Some("a.png".into()),
            data: Some("UE5H".into()),
            path: Some(String::new()),
            ..Default::default()
        };
        let path = AttachmentInput {
            path: Some("/etc/passwd".into()),
            ..Default::default()
        };
        assert!(!names_local_path(std::slice::from_ref(&data)));
        assert!(names_local_path(&[data, path]));
    }

    #[test]
    fn op_actions() {
        assert_eq!(op_action("agents"), Some(Action::Read));
        assert_eq!(op_action("agent_start"), Some(Action::AgentStart));
        assert_eq!(op_action("agent_send"), Some(Action::AgentStart));
        assert_eq!(op_action("agent_queue"), Some(Action::Read));
        assert_eq!(op_action("agent_unqueue"), Some(Action::AgentStart));
        assert_eq!(op_action("agent_chat_log"), Some(Action::Read));
        assert_eq!(op_action("land_tested"), Some(Action::Land));
        assert_eq!(op_action("set_status"), Some(Action::Read));
        assert_eq!(op_action("set_land"), Some(Action::Land));
        assert_eq!(op_action("previews"), Some(Action::Read));
        assert_eq!(op_action("preview_logs"), Some(Action::Read));
        assert_eq!(op_action("preview_start"), Some(Action::Land));
        assert_eq!(op_action("preview_stop"), Some(Action::Write));
        assert_eq!(op_action("agent_options"), Some(Action::Read));
        assert_eq!(op_action("agent_config_set"), Some(Action::Land));
        assert_eq!(op_action("agent_config_unset"), Some(Action::Land));
        assert_eq!(op_action("tasks"), Some(Action::Read));
        assert_eq!(op_action("task_status"), Some(Action::Read));
        assert_eq!(op_action("task_new"), Some(Action::Write));
        assert_eq!(op_action("task_split"), Some(Action::AgentStart));
        assert_eq!(op_action("task_step"), Some(Action::AgentStart));
        assert_eq!(op_action("task_retry"), Some(Action::AgentStart));
        assert_eq!(op_action("task_land"), Some(Action::Land));
        assert_eq!(op_action("task_rm"), Some(Action::Write));
        assert_eq!(op_action("repo_clone"), Some(Action::Settings));
        assert_eq!(op_action("push_register"), Some(Action::Read));
        assert_eq!(op_action("push_test"), Some(Action::Read));
        assert_eq!(op_action("notify_list"), Some(Action::Read));
        assert_eq!(op_action("notify_set"), Some(Action::Settings));
        assert_eq!(op_action("paired_devices"), Some(Action::Read));
        assert_eq!(op_action("paired_device_rename"), Some(Action::Read));
        assert_eq!(op_action("paired_device_remove"), Some(Action::Read));
        assert_eq!(op_action("paired_device_scope"), Some(Action::Tokens));
        assert_eq!(op_action("rm_rf"), None);
        assert_eq!(op_action("accounts"), Some(Action::Read));
        assert_eq!(op_action("account_remove"), Some(Action::Secrets));
        assert_eq!(op_action("account_default"), Some(Action::Secrets));
        assert_eq!(op_action("github_app_status"), Some(Action::Read));
        assert_eq!(op_action("github_app_installations"), Some(Action::Read));
        assert_eq!(op_action("github_app_create"), None, "host only");
        assert_eq!(op_action("github_app_remove"), None, "host only");
    }

    /// A read-scoped or viewer caller can list git accounts but gets a 403
    /// managing them or assigning one to a repo; an owner can.
    #[test]
    fn git_accounts_need_owner_to_manage() {
        use pons_core::permissions::{Permissions, Principal};
        use pons_core::remote::Scope;
        let perms: Permissions =
            toml::from_str("[users]\nphone = \"viewer\"\nlaptop = \"owner\"\n").unwrap();
        let phone = Principal::Token("phone".into());
        let laptop = Principal::Token("laptop".into());
        let decide = |who: &Principal, scope: Scope, action: Action| {
            perms.decide(who, Some(scope), None, action).allowed
        };
        let assign = pons_api::Request::Account {
            set: Some("work".into()),
            clear: false,
        };
        let show = pons_api::Request::Account {
            set: None,
            clear: false,
        };
        assert!(decide(&phone, Scope::Read, op_action("accounts").unwrap()));
        assert!(decide(&phone, Scope::Read, show.action()));
        assert!(!decide(
            &phone,
            Scope::Read,
            op_action("account_remove").unwrap()
        ));
        assert!(!decide(&phone, Scope::Read, assign.action()));
        // An owner's read-scoped token is capped too.
        assert!(!decide(
            &laptop,
            Scope::Read,
            op_action("account_remove").unwrap()
        ));
        assert!(decide(
            &laptop,
            Scope::Admin,
            op_action("account_remove").unwrap()
        ));
        assert!(decide(&laptop, Scope::Admin, assign.action()));
    }
}
