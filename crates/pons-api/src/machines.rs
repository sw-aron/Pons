//! Your machines (L117): the owner's other machines running Pons.
//!
//! Machines on the owner's Tailscale account find each other and let each
//! other in without codes or commands. ponsd does the finding ([`Poller`]):
//! it reads the tailnet, asks each of the owner's machines for access once
//! (`POST /v1/peers/enroll`; the other ponsd decides) and keeps what it
//! learned in `~/.pons/machines.json`. The app lists machines from that file
//! ([`list`]) and sends requests straight to another machine's ponsd
//! ([`rpc`], [`op`], [`follow_events`]). What goes to another machine, from
//! either, goes through `outbound`, which checks that it's still the one
//! that's meant.
//!
//! Sending is for the app, for a person, and for ponsd on the machine General
//! lives on, for General's own tools ([`elsewhere`]). There is deliberately
//! no CLI command, MCP tool or ponsd request that sends for anyone else, and
//! it refuses inside a chat or a lane agent: an agent must not act as the
//! owner on another machine.

pub mod elsewhere;
pub mod general;
pub mod http;
mod outbound;
pub mod trust;

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use pons_core::devices::{self, now};
use pons_core::peers::{self, OwnExclusion, PeerToken, SentClaim};
use pons_core::remote;
use pons_core::tailscale::{Node, Tailnet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::JoinSet;

use http::HttpError;
use outbound::{Destination, Request};

/// How long finding out whether a machine has Pons may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
/// The other machine asks around before it lets one in for the first time.
const ENROLL_TIMEOUT: Duration = Duration::from_secs(30);
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// The app's requests: checks and landings take as long as they take.
const SEND_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// Between tries at a machine that said no.
const FIRST_RETRY: Duration = Duration::from_secs(60);
const MAX_RETRY: Duration = Duration::from_secs(300);
/// The file is written at least this often, so it's known to be current...
const WRITE_EVERY_SECS: i64 = 60;
/// ...and isn't when it's older than this: ponsd isn't running.
const STALE_SECS: i64 = 180;
/// This machine's id when Tailscale hasn't given it one.
const THIS: &str = "this";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Connected,
    /// It's there, but isn't answering properly yet.
    Connecting,
    #[default]
    Offline,
    /// It doesn't let this machine in.
    Refused,
    /// The owner labelled it `shared`: it and the others keep apart.
    Excluded,
}

/// A machine, as the app and `pons machines` list it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Machine {
    /// Tailscale's stable node ID (`this` for this machine while Tailscale
    /// is off).
    pub id: String,
    pub name: String,
    /// Whether it's the one this runs on.
    pub this: bool,
    pub online: bool,
    pub state: State,
    /// Why it isn't connected, for a person.
    pub error: Option<String>,
    /// Its Pons version.
    pub version: Option<String>,
    /// `macos`, `linux` or `windows`.
    pub os: Option<String>,
    /// When it last answered (unix seconds).
    pub last_seen: Option<i64>,
    /// The owner removed it here (Paired devices), so it and this machine
    /// have nothing to do with each other until they allow it again.
    pub removed: bool,
    /// The one General chat lives on it.
    pub general_home: bool,
    /// Its Pons knows about the one General chat (L117, release B).
    pub one_general: bool,
    /// Its projects, as its own `repos` lists them; the last known ones
    /// while it's offline.
    pub repos: Vec<Value>,
}

/// `~/.pons/machines.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Cache {
    #[serde(default)]
    refreshed_at: i64,
    #[serde(default)]
    me: Option<Me>,
    #[serde(default)]
    machines: Vec<Known>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Me {
    id: String,
    name: String,
    ips: Vec<IpAddr>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Known {
    id: String,
    name: String,
    ip: IpAddr,
    port: u16,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    state: State,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    last_seen: Option<i64>,
    /// What it last said about General. None: it has an older Pons.
    #[serde(default)]
    general: Option<general::Said>,
    #[serde(default)]
    repos: Vec<Value>,
}

fn read_cache() -> Cache {
    let mut cache: Cache = std::fs::read(peers::machines_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    // Older cache entries may contain unvalidated replies. Never hand a
    // malformed project to the app, including while its machine is offline.
    for machine in &mut cache.machines {
        machine.repos.retain(valid_repo);
    }
    cache
}

fn valid_repo(value: &Value) -> bool {
    serde_json::from_value::<crate::RepoListing>(value.clone()).is_ok_and(|repo| {
        !repo.entry.path.is_empty() && !repo.entry.path.starts_with(peers::REMOTE_REPO)
    })
}

impl Cache {
    /// The same without what changes all the time.
    fn settled(&self) -> Cache {
        let mut c = self.clone();
        c.refreshed_at = 0;
        for m in &mut c.machines {
            m.last_seen = None;
        }
        c
    }
}

impl Known {
    fn destination(&self) -> Destination {
        Destination {
            node: self.id.clone(),
            ip: self.ip,
            port: self.port,
        }
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(err)?
}

// ---------------------------------------------------------------------------
// The list.

/// The owner's machines, this one first, from what ponsd last found. Reads
/// files only.
pub fn list() -> Result<Vec<Machine>, String> {
    let cache = read_cache();
    let stale = now() - cache.refreshed_at > STALE_SECS;
    let me = cache.me.as_ref();
    let removed = peers::removed().unwrap_or_default();
    let home = general::home(&cache)?;
    let is_home = |id: &str| home.as_ref().is_some_and(|h| h.node == id);
    let mut out = vec![Machine {
        general_home: me.is_some_and(|m| is_home(&m.id)),
        one_general: true,
        id: me.map_or_else(|| THIS.to_owned(), |m| m.id.clone()),
        name: me.map_or_else(crate::devices::host_name, |m| m.name.clone()),
        this: true,
        online: true,
        state: State::Connected,
        error: None,
        version: Some(env!("CARGO_PKG_VERSION").to_owned()),
        os: Some(std::env::consts::OS.to_owned()),
        last_seen: Some(now()),
        removed: false,
        repos: crate::repos()?
            .into_iter()
            .filter_map(|r| serde_json::to_value(r).ok())
            .collect(),
    }];
    out.extend(cache.machines.into_iter().map(|m| {
        let is_removed = removed.iter().any(|r| r.node == m.id);
        let unsure = stale && m.state == State::Connected && !is_removed;
        Machine {
            removed: is_removed,
            general_home: is_home(&m.id),
            one_general: m.general.is_some(),
            id: m.id,
            name: m.name,
            this: false,
            online: m.online,
            state: match m.state {
                // Before ponsd has noticed, too.
                State::Connected | State::Connecting if is_removed => State::Refused,
                _ if unsure => State::Connecting,
                state => state,
            },
            error: if unsure {
                Some("Pons's background service isn't running on this computer".into())
            } else {
                m.error
            },
            version: m.version,
            os: m.os,
            last_seen: m.last_seen,
            repos: m.repos,
        }
    }));
    // A removed one that can't be reached from here (remote access is off
    // there), so it can be allowed again.
    for r in removed {
        if out.iter().all(|m| m.id != r.node) {
            out.push(Machine {
                id: r.node,
                name: r.name,
                this: false,
                online: false,
                state: State::Offline,
                error: None,
                version: None,
                os: None,
                last_seen: None,
                removed: true,
                general_home: false,
                one_general: false,
                repos: Vec::new(),
            });
        }
    }
    // General's home stays it when Tailscale doesn't list the machine.
    if let Some(home) = &home
        && out.iter().all(|m| !m.general_home)
    {
        out.push(Machine {
            id: home.node.clone(),
            name: home.name.clone(),
            this: false,
            online: false,
            state: State::Offline,
            error: None,
            version: None,
            os: None,
            last_seen: None,
            removed: false,
            general_home: true,
            one_general: true,
            repos: Vec::new(),
        });
    }
    Ok(out)
}

/// Something that differs when the list does, cheap enough to look at every
/// few seconds.
pub fn list_version() -> String {
    let cache = read_cache();
    let stale = now() - cache.refreshed_at > STALE_SECS;
    let repos = crate::registered_repos().unwrap_or_default();
    let removed = peers::removed().unwrap_or_default();
    let home = general::home(&cache);
    json!([stale, cache.settled(), repos, removed, home]).to_string()
}

/// The connected machines' ids, to follow their events.
pub fn connected() -> Vec<String> {
    let removed = peers::removed().unwrap_or_default();
    read_cache()
        .machines
        .into_iter()
        .filter(|m| m.state == State::Connected && removed.iter().all(|r| r.node != m.id))
        .map(|m| m.id)
        .collect()
}

/// Let a machine back in that the owner removed from Paired devices here, or
/// that a forgotten device still keeps out. For the owner.
pub fn allow(machine: &str) -> Result<Value, String> {
    crate::chat::approvals::refuse_owner_only_in_runs("which machines may connect")?;
    let cache = read_cache();
    let me = cache.me.as_ref().map(|m| m.id.clone()).unwrap_or_default();
    let is = |id: &str, name: &str| id == machine || name.eq_ignore_ascii_case(machine);
    let mut found: BTreeSet<String> = cache
        .machines
        .iter()
        .filter(|m| is(&m.id, &m.name))
        .map(|m| m.id.clone())
        .collect();
    found.extend(
        peers::removed()
            .map_err(err)?
            .into_iter()
            .filter(|r| is(&r.node, &r.name))
            .map(|r| r.node),
    );
    let excluded = peers::excluded(&me).map_err(err)?;
    if excluded.contains_key(machine) {
        found.insert(machine.to_owned());
    }
    let node = match found.len() {
        0 => {
            return Err(format!(
                "no machine named {machine:?} (see `pons machines`)"
            ));
        }
        1 => found.into_iter().next().expect("one machine"),
        _ => {
            let ids: Vec<String> = found.into_iter().collect();
            return Err(format!(
                "several machines are called {machine:?}; use an id: {}",
                ids.join(", ")
            ));
        }
    };
    let labelled: Vec<String> = devices::devices()
        .map_err(err)?
        .into_iter()
        .filter(|d| peers::is_shared(&d.labels))
        .map(|d| d.id)
        .collect();
    let changed = peers::allow(&node, &labelled).map_err(err)?;
    if let Some(why) = peers::excluded(&me).map_err(err)?.get(&node) {
        return Err(format!(
            "it still has no access: {why}. Take the label off with `pons device label`"
        ));
    }
    Ok(json!({
        "machine": node,
        "allowed": true,
        "changed": changed,
        // A label on another machine is taken off there, or it comes back.
        "note": excluded.get(&node),
    }))
}

// ---------------------------------------------------------------------------
// The app's requests.

fn known(cache: &Cache, machine: &str) -> Result<Known, String> {
    cache
        .machines
        .iter()
        .find(|m| m.id == machine)
        .cloned()
        .ok_or_else(|| "That machine isn't one of yours any more.".to_owned())
}

fn is_this(cache: &Cache, machine: &str) -> bool {
    machine == THIS || cache.me.as_ref().is_some_and(|m| m.id == machine)
}

/// Tokens read from the keychain by this process.
fn tokens() -> &'static Mutex<HashMap<String, PeerToken>> {
    static TOKENS: OnceLock<Mutex<HashMap<String, PeerToken>>> = OnceLock::new();
    TOKENS.get_or_init(Default::default)
}

/// A machine's token; `fresh` reads the keychain again.
async fn token(machine: &str, fresh: bool) -> Result<Option<PeerToken>, String> {
    if !fresh && let Some(t) = tokens().lock().expect("tokens poisoned").get(machine) {
        return Ok(Some(t.clone()));
    }
    let id = machine.to_owned();
    let found = blocking(move || peers::token(&id).map_err(err)).await?;
    let mut map = tokens().lock().expect("tokens poisoned");
    match &found {
        Some(t) => map.insert(machine.to_owned(), t.clone()),
        None => map.remove(machine),
    };
    Ok(found)
}

fn not_in(m: &Known) -> String {
    match (&m.state, &m.error) {
        (State::Excluded, _) => {
            format!("{} is marked as shared, so Pons keeps away from it", m.name)
        }
        (State::Refused, Some(e)) => e.clone(),
        (State::Offline, _) => format!("{} is offline", m.name),
        _ => format!("{} hasn't connected yet", m.name),
    }
}

async fn send(machine: &str, path: &str, body: &Value) -> Result<Value, String> {
    send_within(machine, path, body, SEND_TIMEOUT).await
}

async fn send_within(
    machine: &str,
    path: &str,
    body: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    crate::chat::approvals::refuse_owner_only_in_runs("acting on another machine")?;
    let cache = read_cache();
    let m = known(&cache, machine)?;
    if m.state == State::Excluded {
        return Err(not_in(&m));
    }
    let to = m.destination();
    let mut t = token(machine, false).await?.ok_or_else(|| not_in(&m))?;
    let mut retried = false;
    loop {
        let request = Request {
            method: "POST",
            path,
            token: Some(&t),
            body: Some(body),
        };
        let failed = |e| match e {
            HttpError::Refused(why) => format!("Nothing was sent to {}: {why}", m.name),
            HttpError::Unreachable(_) => format!("{} is offline", m.name),
            HttpError::Failed(e) => format!("Lost the connection to {}: {e}", m.name),
        };
        let reply = http::call(&to, request, timeout).await;
        let (status, value) = reply.map_err(failed)?;
        // ponsd may have got a new token since this process read it. The
        // request wasn't looked at, so it's safe to send again.
        if status == 401
            && !retried
            && let Some(newer) = token(machine, true).await?
            && newer != t
        {
            // Or it's another machine by now.
            outbound::check_now(&to).await.map_err(failed)?;
            retried = true;
            t = newer;
            continue;
        }
        if let Some(e) = value["error"].as_str() {
            return Err(match status {
                200 => e.to_owned(),
                401 => format!("{} is being reconnected. Try again in a minute.", m.name),
                _ => format!("{}: {e}", m.name),
            });
        }
        if status != 200 {
            return Err(format!("{} answered with an error ({status})", m.name));
        }
        return Ok(value["result"].clone());
    }
}

/// A repo request (`{"method", "params"}`) to a machine, as the person using
/// the app. `repo` is a path there.
pub async fn rpc(machine: &str, repo: &str, request: &Value) -> Result<Value, String> {
    rpc_within(machine, repo, request, SEND_TIMEOUT).await
}

async fn rpc_within(
    machine: &str,
    repo: &str,
    request: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    if request["method"].as_str().is_none_or(str::is_empty) {
        return Err("bad request: no method".into());
    }
    if is_this(&read_cache(), machine) {
        let request =
            serde_json::from_value(request.clone()).map_err(|e| format!("bad request: {e}"))?;
        return crate::dispatch(Path::new(repo), request).await;
    }
    let mut body = json!({ "id": 1, "repo": repo, "method": request["method"] });
    if let Some(params) = request.get("params").filter(|p| !p.is_null()) {
        body["params"] = params.clone();
    }
    send_within(machine, "/v1/rpc", &body, timeout).await
}

/// One of a machine's `/v1/op/<name>` helpers.
pub async fn op(machine: &str, name: &str, args: &Value) -> Result<Value, String> {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    if name.is_empty() || !name.chars().all(plain) {
        return Err(format!("no operation named {name:?}"));
    }
    if is_this(&read_cache(), machine) {
        return Err("that's this machine: use its own commands".into());
    }
    send(machine, &format!("/v1/op/{name}"), args).await
}

/// Follow a machine's events until the connection ends (`Err` says why).
/// `on_open` runs once it's connected.
pub async fn follow_events(
    machine: &str,
    on_open: impl FnMut(),
    on_event: impl FnMut(Value),
) -> Result<(), String> {
    crate::chat::approvals::refuse_owner_only_in_runs("following another machine")?;
    let cache = read_cache();
    let m = known(&cache, machine)?;
    // The keychain again each time: the last one may be why it ended.
    let t = token(machine, true).await?.ok_or_else(|| not_in(&m))?;
    match http::events(&m.destination(), &t, on_open, on_event).await {
        Ok(200) => Ok(()),
        Ok(status) => Err(format!("{} answered {status}", m.name)),
        Err(e) => Err(format!("{}: {}", m.name, e.message())),
    }
}

// ---------------------------------------------------------------------------
// Which machines are shared.

/// Whether a device is this machine on the tailnet, going by the names and
/// addresses it's reached at (and what it called itself).
fn is_node(hosts: &[String], node: &Node) -> bool {
    hosts.iter().any(|host| {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if let Ok(ip) = host.parse::<IpAddr>() {
            return node.ips.contains(&ip);
        }
        let host = host.strip_suffix(".local").unwrap_or(&host);
        !host.is_empty() && (host == node.dns_name || host == node.short_name())
    })
}

/// What an ssh target means doesn't change often; don't ask ssh every time.
fn ssh_hosts(target: &str) -> Vec<String> {
    type Hosts = Mutex<HashMap<String, (Instant, Vec<String>)>>;
    static HOSTS: OnceLock<Hosts> = OnceLock::new();
    let hosts = HOSTS.get_or_init(Default::default);
    if let Some((at, found)) = hosts.lock().expect("ssh hosts poisoned").get(target)
        && at.elapsed() < Duration::from_secs(60)
    {
        return found.clone();
    }
    let found = crate::devices_ssh::hosts(target);
    hosts
        .lock()
        .expect("ssh hosts poisoned")
        .insert(target.to_owned(), (Instant::now(), found.clone()));
    found
}

/// Bring this machine's own exclusions up to date with its devices' labels.
/// An error means they're unknown, so nobody should be let in. Blocks.
pub fn update_exclusions(net: &Tailnet) -> Result<(), String> {
    let devices = devices::devices().map_err(err)?;
    let mut found = Vec::new();
    for d in devices.iter().filter(|d| peers::is_shared(&d.labels)) {
        let mut hosts: Vec<String> = devices::device_url_host(&d.url)
            .map(str::to_owned)
            .into_iter()
            .collect();
        if let Some(target) = &d.ssh {
            hosts.extend(ssh_hosts(target));
        }
        let nodes = |hosts: &[String]| -> Vec<&Node> {
            net.peers.iter().filter(|n| is_node(hosts, n)).collect()
        };
        let mut matched = nodes(&hosts);
        // Reached some other way (a local address): go by its own name.
        if matched.is_empty() {
            matched = nodes(std::slice::from_ref(&d.info.hostname));
        }
        found.extend(matched.into_iter().map(|node| OwnExclusion {
            node: node.id.clone(),
            device: d.id.clone(),
            name: d.name.clone(),
        }));
    }
    let labels: Vec<(String, bool)> = devices
        .iter()
        .map(|d| (d.id.clone(), peers::is_shared(&d.labels)))
        .collect();
    peers::set_own(&labels, found).map_err(err)
}

fn pons_port() -> u16 {
    remote::read_config().unwrap_or_default().tailscale_port()
}

fn destination(node: &Node, port: u16) -> Option<Destination> {
    Some(Destination {
        node: node.id.clone(),
        ip: node.ip()?,
        port,
    })
}

fn is_phone(node: &Node) -> bool {
    ["ios", "android", "tvos"].contains(&node.os.to_ascii_lowercase().as_str())
}

/// The owner's machines that could have Pons.
fn candidates(net: &Tailnet) -> impl Iterator<Item = &Node> {
    net.peers
        .iter()
        .filter(|n| net.is_mine(n) && !is_phone(n) && n.ip().is_some())
}

/// Ask machines which ones are shared, and what they say about General. One
/// that doesn't answer is skipped.
async fn hear_from(net: &Tailnet, nodes: Vec<Node>) -> Result<general::Heard, String> {
    let port = pons_port();
    let mut asking = JoinSet::new();
    for node in nodes {
        let Some(to) = destination(&node, port) else {
            continue;
        };
        asking.spawn(async move {
            let request = Request {
                method: "GET",
                path: "/v1/peers/exclusions",
                token: None,
                body: None,
            };
            let reply = http::call(&to, request, PROBE_TIMEOUT).await;
            (node, reply)
        });
    }
    let mut heard: Vec<(Node, Vec<SentClaim>)> = Vec::new();
    let mut general = general::Heard::new();
    while let Some(asked) = asking.join_next().await {
        if let Ok((node, Ok((200, body)))) = asked
            && body["node"].as_str() == Some(node.id.as_str())
            && let Ok(claims) = serde_json::from_value(body["claims"].clone())
        {
            general.insert(node.id.clone(), general::Said::from_reply(&body));
            heard.push((node, claims));
        }
    }
    let me = net.me.id.clone();
    blocking(move || {
        let let_in: Vec<String> = remote::list_tokens()
            .map_err(err)?
            .into_iter()
            .filter(|t| t.is_peer())
            .filter_map(|t| t.node)
            .collect();
        // First what machines say of themselves, so it isn't overruled by an
        // older copy someone passes on.
        for own in [true, false] {
            for (node, claims) in &heard {
                let claims: Vec<SentClaim> = claims
                    .iter()
                    .filter(|c| (c.origin == node.id) == own)
                    .cloned()
                    .collect();
                let trusted = let_in.contains(&node.id)
                    && peers::refusal(&me, &node.id).map_err(err)?.is_none();
                peers::hear(&me, &node.id, &node.display_name(), trusted, &claims).map_err(err)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("couldn't save which machines are shared: {e}"))?;
    Ok(general)
}

/// Ask the owner's other machines which ones are shared, before letting in
/// one (`node`) that hasn't been in before: the label may be on any of them.
pub async fn ask_around(net: &Tailnet, node: &str) -> Result<(), String> {
    let excluded = peers::excluded(&net.me.id).map_err(err)?;
    let others = candidates(net)
        .filter(|n| n.online && !n.expired && n.id != node && !excluded.contains_key(&n.id))
        .cloned()
        .collect();
    hear_from(net, others).await.map(|_| ())
}

// ---------------------------------------------------------------------------
// Finding them (ponsd).

/// Looks for the owner's machines, over and over.
#[derive(Default)]
pub struct Poller {
    tokens: HashMap<String, PeerToken>,
    /// Machines that said no: how often, and when to ask again.
    refused: HashMap<String, (u32, Instant)>,
}

/// How reaching a machine went.
enum Reached {
    Connected(PeerToken, Vec<Value>),
    /// It doesn't let this machine in. `asked`: it said so just now.
    Refused {
        why: String,
        asked: bool,
    },
    NotYet(String),
}

/// Whether there's a ponsd, and its version.
async fn health(to: &Destination) -> Option<String> {
    match http::health(to, PROBE_TIMEOUT).await {
        Ok((200, body)) if body["name"] == "ponsd" => {
            Some(body["version"].as_str().unwrap_or("").to_owned())
        }
        _ => None,
    }
}

/// Ask a machine for access. Ok(None): it isn't ready.
async fn enroll(to: &Destination, name: &str) -> Result<PeerToken, Reached> {
    let id = to.node.as_str();
    let request = Request {
        method: "POST",
        path: "/v1/peers/enroll",
        token: None,
        body: Some(&json!({})),
    };
    let reply = http::call(to, request, ENROLL_TIMEOUT).await;
    let refused = |why: String| Reached::Refused { why, asked: true };
    match reply {
        Ok((200, body)) => {
            let secret = body["token"].as_str().unwrap_or("");
            let plain = secret
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !secret.starts_with(remote::TOKEN_PREFIX) || !plain {
                return Err(Reached::NotYet(format!("{name} gave a malformed answer")));
            }
            // Its address may have become another machine's since Tailscale
            // was asked. That one's token, kept as this one's, would send it
            // what's meant for this one.
            if body["node"].as_str() != Some(id) {
                return Err(Reached::NotYet(format!("{name}: another machine answered")));
            }
            let token = PeerToken(secret.to_owned());
            let (id, t) = (id.to_owned(), token.clone());
            blocking(move || peers::store_token(&id, &t).map_err(err))
                .await
                .map_err(|e| refused(format!("Couldn't save the key for {name}: {e}")))?;
            Ok(token)
        }
        Ok((401 | 404, _)) => Err(refused(format!(
            "{name} has an older Pons. Update it there."
        ))),
        Ok((403, body)) => Err(refused(format!(
            "{name} doesn't let this computer in: {}",
            body["error"].as_str().unwrap_or("it didn't say why")
        ))),
        Ok((status, _)) => Err(Reached::NotYet(format!("{name} answered {status}"))),
        Err(e) => Err(Reached::NotYet(format!("{name}: {}", e.message()))),
    }
}

/// Get a machine's projects, asking for access first if need be.
async fn reach(to: Destination, name: String, token: Option<PeerToken>, may_ask: bool) -> Reached {
    let mut token = match token {
        Some(t) => Some(t),
        None => {
            let id = to.node.clone();
            match blocking(move || peers::token(&id).map_err(err)).await {
                Ok(t) => t,
                Err(e) => return Reached::NotYet(e),
            }
        }
    };
    let mut asked = false;
    loop {
        let t = match token.take() {
            Some(t) => t,
            None if asked || !may_ask => {
                return Reached::Refused {
                    why: format!("{name} doesn't let this computer in"),
                    asked: false,
                };
            }
            None => {
                asked = true;
                match enroll(&to, &name).await {
                    Ok(t) => t,
                    Err(no) => return no,
                }
            }
        };
        let request = Request {
            method: "POST",
            path: "/v1/op/repos",
            token: Some(&t),
            body: Some(&json!({})),
        };
        match http::call(&to, request, LIST_TIMEOUT).await {
            Ok((200, body)) if body["result"].is_array() => {
                let repos = body["result"].as_array().cloned().unwrap_or_default();
                if !repos.iter().all(valid_repo) {
                    return Reached::NotYet(format!("{name} gave a malformed project list"));
                }
                return Reached::Connected(t, repos);
            }
            // The token isn't good any more: ask for another, once.
            Ok((401, _)) => {}
            Ok((403, body)) => {
                return Reached::Refused {
                    why: format!(
                        "{name} doesn't let this computer in: {}",
                        body["error"].as_str().unwrap_or("it didn't say why")
                    ),
                    asked: false,
                };
            }
            Ok((status, body)) => {
                let why = body["error"].as_str().map(str::to_owned);
                let why = why.unwrap_or_else(|| format!("it answered {status}"));
                return Reached::NotYet(format!("{name}: {why}"));
            }
            Err(e) => return Reached::NotYet(format!("{name}: {}", e.message())),
        }
    }
}

impl Poller {
    /// Look once. Says whether the list changed.
    pub async fn look(&mut self) -> Result<bool, String> {
        let old = read_cache();
        let net = blocking(|| {
            let net = trust::tailnet_now()?;
            net.owner()?;
            Ok(net)
        })
        .await;
        let home = general::home(&old)?;
        let mut found = None;
        let mut next = match net {
            Ok(net) => {
                let (next, heard) = self.find(&net, &old).await?;
                found = Some((net, heard));
                next
            }
            // Nothing found yet, and no way to look.
            Err(_) if old.machines.is_empty() => return Ok(false),
            Err(_) => {
                let mut next = old.clone();
                for m in &mut next.machines {
                    go_offline(m, None);
                }
                next
            }
        };
        next.refreshed_at = now();
        let changed = next.settled() != old.settled();
        if changed || next.refreshed_at - old.refreshed_at >= WRITE_EVERY_SECS {
            let text = serde_json::to_string(&next).map_err(err)?;
            peers::write_machines(&text).map_err(err)?;
        }
        let Some((net, heard)) = found else {
            return Ok(changed);
        };
        // Who these machines are comes first: General living nowhere yet is
        // no reason not to list them.
        let moved = blocking(move || {
            let was = old.me.as_ref().map(|m| m.id.as_str());
            general::settle(&net, was, &next, &heard)?;
            Ok(general::home(&next)? != home)
        })
        .await?;
        Ok(changed || moved)
    }

    async fn find(
        &mut self,
        net: &Tailnet,
        old: &Cache,
    ) -> Result<(Cache, general::Heard), String> {
        let port = pons_port();
        let mine: Vec<Node> = candidates(net).cloned().collect();

        // Which of them have Pons.
        let mut probing = JoinSet::new();
        for node in mine.iter().filter(|n| n.online && !n.expired) {
            if let Some(to) = destination(node, port) {
                probing.spawn(async move {
                    let version = health(&to).await;
                    (to.node, version)
                });
            }
        }
        let mut versions: HashMap<String, String> = HashMap::new();
        while let Some(probed) = probing.join_next().await {
            if let Ok((id, Some(version))) = probed {
                versions.insert(id, version);
            }
        }

        // Which are shared.
        let n = net.clone();
        blocking(move || update_exclusions(&n)).await?;
        let excluded = peers::excluded(&net.me.id).map_err(err)?;
        let asked = mine
            .iter()
            .filter(|n| versions.contains_key(&n.id) && !excluded.contains_key(&n.id))
            .cloned()
            .collect();
        let heard = hear_from(net, asked).await?;
        let excluded = peers::excluded(&net.me.id).map_err(err)?;
        let removed = peers::removed().map_err(err)?;

        // The rest let this one in, or say why not.
        let mut reaching = JoinSet::new();
        for node in &mine {
            if !versions.contains_key(&node.id)
                || excluded.contains_key(&node.id)
                || removed.iter().any(|r| r.node == node.id)
            {
                continue;
            }
            let Some(to) = destination(node, port) else {
                continue;
            };
            let may_ask = self
                .refused
                .get(&node.id)
                .is_none_or(|(_, again)| Instant::now() >= *again);
            let (id, name) = (node.id.clone(), node.display_name());
            let token = self.tokens.get(&id).cloned();
            reaching.spawn(async move {
                let reached = reach(to, name, token, may_ask).await;
                (id, reached)
            });
        }
        let mut reached: HashMap<String, Reached> = HashMap::new();
        while let Some(r) = reaching.join_next().await {
            if let Ok((id, r)) = r {
                reached.insert(id, r);
            }
        }

        let mut machines = Vec::new();
        for node in &mine {
            let Some(ip) = node.ip() else { continue };
            let before = old.machines.iter().find(|m| m.id == node.id);
            let version = versions.get(&node.id);
            if before.is_none() && version.is_none() {
                continue;
            }
            let mut m = before.cloned().unwrap_or_else(|| Known {
                id: node.id.clone(),
                name: String::new(),
                ip,
                port,
                online: false,
                state: State::Connecting,
                error: None,
                version: None,
                os: None,
                last_seen: None,
                general: None,
                repos: Vec::new(),
            });
            if let Some(said) = heard.get(&node.id) {
                m.general = said.clone();
            }
            m.name = node.display_name();
            m.ip = ip;
            m.port = port;
            m.os = Some(node.os.to_ascii_lowercase()).filter(|os| !os.is_empty());
            let name = m.name.clone();
            if excluded.contains_key(&node.id) {
                m.state = State::Excluded;
                m.online = version.is_some();
                m.error = Some(format!(
                    "{name} is marked as shared, so Pons keeps away from it"
                ));
                m.repos.clear();
            } else if version.is_none() {
                let why = if node.expired {
                    Some(format!("{name} has to sign in to Tailscale again"))
                } else {
                    node.online.then(|| format!("Pons isn't running on {name}"))
                };
                go_offline(&mut m, why);
            } else {
                m.online = true;
                m.error = None;
                match reached.remove(&node.id) {
                    Some(Reached::Connected(token, repos)) => {
                        self.tokens.insert(node.id.clone(), token);
                        self.refused.remove(&node.id);
                        m.state = State::Connected;
                        m.repos = repos;
                    }
                    Some(Reached::Refused { why, asked }) => {
                        self.tokens.remove(&node.id);
                        // Keep the reason it gave when it was last asked.
                        if asked || m.state != State::Refused || before.is_none() {
                            m.error = Some(why);
                        } else {
                            m.error = before.and_then(|b| b.error.clone());
                        }
                        m.state = State::Refused;
                        if asked {
                            let entry = self
                                .refused
                                .entry(node.id.clone())
                                .or_insert((0, Instant::now()));
                            let wait = FIRST_RETRY * 2u32.pow(entry.0.min(4));
                            *entry = (entry.0 + 1, Instant::now() + wait.min(MAX_RETRY));
                        }
                    }
                    Some(Reached::NotYet(why)) => {
                        m.state = State::Connecting;
                        m.error = Some(why);
                    }
                    None => m.state = State::Connecting,
                }
            }
            if let Some(version) = version {
                m.version = Some(version.clone()).filter(|v| !v.is_empty());
                m.last_seen = Some(now());
            }
            machines.push(m);
        }
        machines.sort_by_key(|m| (m.name.to_lowercase(), m.id.clone()));
        let found = Cache {
            refreshed_at: 0,
            me: Some(Me {
                id: net.me.id.clone(),
                name: net.me.display_name(),
                ips: net.me.ips.clone(),
            }),
            machines,
        };
        Ok((found, heard))
    }
}

fn go_offline(m: &mut Known, why: Option<String>) {
    m.online = false;
    if m.state != State::Excluded {
        m.state = State::Offline;
        m.error = why;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_project_lists_must_be_safe_to_render_and_route() {
        let valid = json!({"name": "project", "path": "/project", "added_at": 1});
        assert!(valid_repo(&valid));
        let mut windows = valid.clone();
        windows["path"] = json!(r"C:\code\project");
        windows["future_field"] = json!(true);
        assert!(valid_repo(&windows));
        for bad in [
            Value::Null,
            json!(7),
            json!({}),
            json!({"path": "/project"}),
        ] {
            assert!(!valid_repo(&bad));
        }
        for (field, value) in [
            ("path", json!("")),
            ("path", json!("@machine:nOther:/project")),
            ("name", json!(null)),
            ("remote_url", json!({})),
        ] {
            let mut bad = valid.clone();
            bad[field] = value;
            assert!(!valid_repo(&bad), "{bad}");
        }
    }

    fn node() -> Node {
        Node {
            id: "nShared".into(),
            user: 7,
            host_name: "LAPTOP-ABCD1234".into(),
            dns_name: "laptop-abcd1234.tail1a2b3c.ts.net".into(),
            ips: vec!["100.64.0.9".parse().unwrap()],
            ..Default::default()
        }
    }

    #[test]
    fn a_device_is_matched_to_its_machine() {
        let matches = |host: &str| is_node(&[host.to_owned()], &node());
        for yes in [
            "laptop-abcd1234.tail1a2b3c.ts.net",
            "Laptop-ABCD1234.tail1a2b3c.ts.net.",
            "LAPTOP-ABCD1234",
            "laptop-abcd1234.local",
            "100.64.0.9",
        ] {
            assert!(matches(yes), "{yes}");
        }
        for no in [
            "",
            "laptop",
            "laptop-abcd1234.other.ts.net",
            "100.64.0.8",
            "tail1a2b3c.ts.net",
        ] {
            assert!(!matches(no), "{no}");
        }
        assert!(!is_node(&["".to_owned()], &Node::default()));
    }

    #[test]
    fn offline_machines_keep_their_repos() {
        let mut m: Known = serde_json::from_value(json!({
            "id": "nA", "name": "Mac mini", "ip": "100.64.0.2", "port": 7878, "online": true,
            "state": "connected", "repos": [{"name": "pons", "path": "/x"}],
        }))
        .unwrap();
        go_offline(&mut m, None);
        assert_eq!((m.state, m.online), (State::Offline, false));
        assert_eq!(m.repos.len(), 1);
        assert_eq!(not_in(&m), "Mac mini is offline");
        m.state = State::Excluded;
        go_offline(&mut m, None);
        assert_eq!(m.state, State::Excluded);
    }

    /// The app's side reads these names.
    #[test]
    fn the_list_has_the_agreed_shape() {
        let m = Machine {
            id: "n1".into(),
            name: "Mac mini".into(),
            this: false,
            online: true,
            state: State::Connected,
            error: None,
            version: None,
            os: None,
            last_seen: None,
            removed: false,
            general_home: false,
            one_general: true,
            repos: vec![],
        };
        assert_eq!(
            serde_json::to_value(m).unwrap(),
            json!({"id": "n1", "name": "Mac mini", "this": false, "online": true,
                "state": "connected", "error": null, "version": null, "os": null,
                "last_seen": null, "removed": false, "general_home": false,
                "one_general": true, "repos": []})
        );
    }
}
