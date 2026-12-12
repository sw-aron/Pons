//! Connector sign-in requests (L143): an agent that needs an MCP server the
//! owner hasn't signed in to asks with `pons_connector_signin`; the chat
//! gets a "needs sign-in" card, like a secret request's
//! ([`super::secrets`]). Nothing about it goes in the chat's text.
//!
//! - **Asking** ([`ask`]): a chat (a repo's main chat or General) or a lane
//!   agent names a server one of the CLIs has and says why. The request
//!   lives in Pons's `connector-requests.json` and the chat gets a
//!   `connector_sign_in` entry, which the apps show as a card. Asking
//!   doesn't open a browser or start anything.
//! - **Answering**: only the owner. The card's Sign in button starts the
//!   CLI's own sign-in in `ponsd` ([`crate::connectors::sign_in_start`],
//!   with the request's id); Dismiss declines it ([`decline`]). When a
//!   sign-in ends, [`settle`] records it and tells the chat (a Pons event in
//!   a main chat or General, a message in a lane chat): fixed words, never
//!   anything the CLI printed. A failed sign-in leaves the card open to try
//!   again.
//! - A request is for the owner's own Claude Code and Codex, so it grants
//!   the chat nothing: no scope, no lane closing to follow. Open ones expire
//!   after [`OPEN_FOR_MS`].

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use pons_core::connectors::Client;
use serde::{Deserialize, Serialize};

use super::shell::Target;
use super::{ChatEntryKind, now_ms};
use crate::connectors::{ServerRef, SignIn, SignInState};

/// How long a request waits for the owner.
pub const OPEN_FOR_MS: i64 = 24 * 3600 * 1000;
/// Open requests one chat may have.
pub const MAX_OPEN: usize = 10;
/// A reason, at most (characters, one line).
pub const REASON_MAX: usize = 300;
/// Closed requests kept (the latest), across chats.
const KEEP_CLOSED: usize = 200;
/// Requests a chat's status shows: the open ones, then the latest closed.
const SHOWN: usize = 30;

/// The `source` of the Pons events that tell a chat about its requests.
pub const CONNECTOR_SOURCE: &str = "connector";

/// Where a request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    /// Waiting for the owner (also after a sign-in that didn't work).
    Open,
    /// Signed in for every client it names.
    SignedIn,
    /// The owner dismissed it.
    Declined,
    /// Nobody answered in time.
    Expired,
}

/// One sign-in made for a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub client: Client,
    pub state: SignInState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub at: i64,
}

/// A request to sign in to an MCP server. `name` and `reason` are an
/// agent's words: clients show them as plain text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectorRequest {
    /// Counts up across this computer's chats.
    pub id: u64,
    /// The server's name, as the CLIs have it.
    pub name: String,
    /// The CLIs to sign in with.
    pub clients: Vec<Client>,
    /// Which server each of them means (scope and project), as the CLI
    /// sees it in the chat's project when it was asked: the card signs in
    /// to exactly these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<ServerRef>,
    pub reason: String,
    /// The chat's repo root (or General's workspace).
    pub repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    pub status: RequestStatus,
    pub asked_by: String,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_by: Option<String>,
    /// The sign-ins made for it, latest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
}

impl ConnectorRequest {
    fn in_chat(&self, root: &Path, lane: Option<&str>) -> bool {
        same_path(&self.repo, root) && self.lane.as_deref() == lane
    }

    /// The clients signed in for it so far.
    pub fn signed_in(&self) -> Vec<Client> {
        self.clients
            .iter()
            .copied()
            .filter(|c| {
                self.attempts
                    .iter()
                    .any(|a| a.client == *c && a.state == SignInState::SignedIn)
            })
            .collect()
    }

    /// As status shows it: one past its time is expired.
    fn shown(&self, now: i64) -> Self {
        let mut r = self.clone();
        if r.status == RequestStatus::Open && r.expires_at <= now {
            r.status = RequestStatus::Expired;
        }
        r
    }
}

/// `pons_connector_signin`: the request, and what the agent does next.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectorAsked {
    pub request: ConnectorRequest,
    /// It was already asked for in this chat and still open: no new card.
    pub already_open: bool,
    pub next: String,
}

fn same_path(stored: &str, path: &Path) -> bool {
    let canon = |p: &Path| pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    Path::new(stored) == path || canon(Path::new(stored)) == canon(path)
}

// ---------- the store: `~/.pons/connector-requests.json` ----------

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    last_id: u64,
    #[serde(default)]
    requests: Vec<ConnectorRequest>,
}

fn store_path() -> PathBuf {
    pons_core::registry::pons_home().join("connector-requests.json")
}

fn read_store() -> Result<Store, String> {
    let path = store_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            serde_json::from_str(&text).map_err(|e| format!("reading {}: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

impl Store {
    fn save(&self) -> Result<(), String> {
        let path = store_path();
        let tmp = path.with_extension(format!("json.{}", std::process::id()));
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        pons_platform::private::write(&tmp, text)
            .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("saving {}: {e}", path.display()))
    }

    /// Expire what's past its time and keep the latest closed ones.
    fn tidy(&mut self, now: i64) {
        for r in &mut self.requests {
            if r.status == RequestStatus::Open && r.expires_at <= now {
                r.status = RequestStatus::Expired;
                r.closed_at = Some(now);
            }
        }
        let closed = self
            .requests
            .iter()
            .filter(|r| r.status != RequestStatus::Open)
            .count();
        let mut skip = closed.saturating_sub(KEEP_CLOSED);
        self.requests.retain(|r| {
            if skip > 0 && r.status != RequestStatus::Open {
                skip -= 1;
                false
            } else {
                true
            }
        });
    }
}

/// Change the store under its lock.
fn with_store<T>(f: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, String> {
    let home = pons_core::registry::pons_home();
    std::fs::create_dir_all(&home)
        .map_err(|e| format!("Pons can't change its connector requests ({e})"))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("connector-requests.lock"))
        .map_err(|e| format!("Pons can't change its connector requests ({e})"))?;
    lock.lock()
        .map_err(|e| format!("locking connector requests: {e}"))?;
    let mut store = read_store()?;
    store.tidy(now_ms());
    let out = f(&mut store)?;
    store.save()?;
    drop(lock);
    Ok(out)
}

fn one_line(text: &str, max: usize) -> String {
    let line: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if line.chars().count() > max {
        line.chars().take(max - 1).collect::<String>() + "…"
    } else {
        line
    }
}

fn local_user() -> String {
    pons_core::Actor::human(pons_platform::user_name()).to_string()
}

/// Answering is a person's.
fn person(by: Option<&str>) -> Result<String, String> {
    let by = by
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(local_user);
    let actor: pons_core::Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != pons_core::ActorKind::Human {
        return Err(format!(
            "only the owner answers a connector sign-in request (not {by}), on its card in the app"
        ));
    }
    Ok(by)
}

fn labels(clients: &[Client]) -> String {
    clients
        .iter()
        .map(|c| c.label())
        .collect::<Vec<_>>()
        .join(" and ")
}

// ---------- asking ----------

/// Ask the owner to sign in to `name`: a card in the chat. Asking again for
/// a server that's still asked for in this chat returns that request.
pub fn ask(
    target: &Target,
    name: &str,
    clients: &[String],
    reason: &str,
    by: Option<&str>,
) -> Result<ConnectorAsked, String> {
    let name = name.trim();
    let root = target.root();
    let servers = crate::connectors::servers_for_card(name, clients, root)?;
    let clients: Vec<Client> = servers.iter().map(|s| s.client).collect();
    let reason = one_line(reason, REASON_MAX);
    if reason.is_empty() {
        return Err("say why you need it (reason): the owner reads it on the card".into());
    }
    let lane = target.lane();
    if let Target::Lane(root, lane) = target
        && !crate::agent_chat::has_chat(root, lane)
    {
        return Err(format!("lane {lane:?} has no agent chat to ask in"));
    }
    let repo = root.to_string_lossy().into_owned();
    let asked_by = by
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_owned)
        .or_else(super::approvals::run_actor)
        .unwrap_or_else(local_user);
    let (request, already_open) = with_store(|store| {
        if let Some(open) = store
            .requests
            .iter()
            .find(|r| r.status == RequestStatus::Open && r.name == name && r.in_chat(root, lane))
        {
            return Ok((open.clone(), true));
        }
        let open = store
            .requests
            .iter()
            .filter(|r| r.status == RequestStatus::Open && r.in_chat(root, lane))
            .count();
        if open >= MAX_OPEN {
            return Err(format!(
                "{open} sign-in requests already wait for the owner in this chat; wait for them to be answered"
            ));
        }
        store.last_id += 1;
        let now = now_ms();
        let request = ConnectorRequest {
            id: store.last_id,
            name: name.to_owned(),
            clients: clients.clone(),
            servers: servers.clone(),
            reason: reason.clone(),
            repo: repo.clone(),
            lane: lane.map(str::to_owned),
            status: RequestStatus::Open,
            asked_by: asked_by.clone(),
            created_at: now,
            expires_at: now + OPEN_FOR_MS,
            closed_at: None,
            closed_by: None,
            attempts: Vec::new(),
        };
        store.requests.push(request.clone());
        Ok((request, false))
    })?;
    if !already_open {
        let card = ChatEntryKind::ConnectorSignIn {
            id: request.id,
            name: request.name.clone(),
            clients: request.clients.clone(),
            servers: request.servers.clone(),
            reason: request.reason.clone(),
            asked_by: request.asked_by.clone(),
        };
        let pushed = match target {
            Target::Lane(root, lane) => crate::agent_chat::push_open(root, lane, card).map(|_| ()),
            Target::Main(_) => target
                .update(|chat, _| Ok(chat.push_entry(card)))
                .map(|_| ()),
        };
        if let Err(e) = pushed {
            let id = request.id;
            let _ = with_store(|store| {
                store.requests.retain(|r| r.id != id);
                Ok(())
            });
            return Err(e);
        }
    }
    let next = format!(
        "The owner sees a card asking them to sign in to the MCP server {name} for {} (request #{}). Signing in happens in \
their browser, started from the card; you never see a URL, code or token. Don't ask them to run `claude` or `/mcp` \
themselves, or to paste anything in the chat. You get a message when the sign-in finishes or they dismiss the card; \
meanwhile carry on with other work or end your turn.",
        labels(&request.clients),
        request.id,
    );
    Ok(ConnectorAsked {
        request,
        already_open,
        next,
    })
}

// ---------- answering ----------

/// Check that request `id` may be answered by signing in to `name` with
/// `client` in `scope` and `project`: open, and for that very server (the
/// one the card names for that client).
pub fn check_open(
    id: u64,
    name: &str,
    client: Client,
    scope: Option<&str>,
    project: Option<&str>,
) -> Result<(), String> {
    let store = read_store()?;
    let r = store
        .requests
        .iter()
        .find(|r| r.id == id)
        .ok_or_else(|| format!("no connector sign-in request #{id}"))?;
    let r = r.shown(now_ms());
    if r.status != RequestStatus::Open {
        return Err(format!(
            "connector sign-in request #{id} is {}",
            match r.status {
                RequestStatus::SignedIn => "already signed in",
                RequestStatus::Declined => "dismissed",
                _ => "expired; the agent can ask again",
            }
        ));
    }
    if r.name != name || !r.clients.contains(&client) {
        return Err(format!(
            "connector sign-in request #{id} is for {} with {}",
            r.name,
            labels(&r.clients)
        ));
    }
    // The card names the server (requests from before it did name only a
    // client): signing in to another server by that name doesn't answer it.
    if let Some(server) = r.servers.iter().find(|s| s.client == client)
        && (scope != Some(server.scope.as_str()) || project != server.project.as_deref())
    {
        return Err(format!(
            "connector sign-in request #{id} is for {}'s {} server {}{}",
            client.label(),
            server.scope,
            r.name,
            server
                .project
                .as_deref()
                .map(|p| format!(" in {p}"))
                .unwrap_or_default()
        ));
    }
    Ok(())
}

/// Dismiss a request, as a person. The agent is told.
pub fn decline(root: &Path, id: u64, by: Option<&str>) -> Result<ConnectorRequest, String> {
    let by = person(by)?;
    let request = with_store(|store| {
        let r = store
            .requests
            .iter_mut()
            .find(|r| r.id == id && same_path(&r.repo, root))
            .ok_or_else(|| format!("no connector sign-in request #{id} in this chat's project"))?;
        if r.status != RequestStatus::Open {
            return Err(format!(
                "connector sign-in request #{id} isn't open any more"
            ));
        }
        r.status = RequestStatus::Declined;
        r.closed_at = Some(now_ms());
        r.closed_by = Some(by.clone());
        Ok(r.clone())
    })?;
    tell(
        &request,
        &format!(
            "The owner dismissed your request to sign in to the MCP server {} (request #{}). Carry on without it, or ask \
what they'd like instead.",
            request.name, request.id
        ),
        &by,
    );
    Ok(request)
}

/// A sign-in made for request `id` ended (in `ponsd`): record it and tell
/// the chat. The root of a main chat (or General) that was told, which
/// `ponsd` wakes to hear it.
pub fn settle(id: u64, sign_in: &SignIn) -> Result<Option<PathBuf>, String> {
    if sign_in.state == SignInState::Running {
        return Ok(None);
    }
    let request = with_store(|store| {
        let Some(r) = store.requests.iter_mut().find(|r| r.id == id) else {
            return Ok(None);
        };
        if r.status != RequestStatus::Open || r.name != sign_in.name {
            return Ok(None);
        }
        let now = now_ms();
        r.attempts.push(Attempt {
            client: sign_in.client,
            state: sign_in.state,
            error: sign_in.error.clone(),
            at: now,
        });
        if r.signed_in().len() == r.clients.len() {
            r.status = RequestStatus::SignedIn;
            r.closed_at = Some(now);
            r.closed_by = Some(sign_in.by.clone());
        }
        Ok(Some(r.clone()))
    })?;
    let Some(request) = request else {
        return Ok(None);
    };
    let client = sign_in.client.label();
    let text = match sign_in.state {
        SignInState::SignedIn => {
            let left: Vec<Client> = request
                .clients
                .iter()
                .copied()
                .filter(|c| !request.signed_in().contains(c))
                .collect();
            format!(
                "The owner signed in to the MCP server {} for {client} (request #{}).{} Sessions that start from now on \
can use its tools; a session already running may need its MCP servers reconnected.",
                request.name,
                request.id,
                if left.is_empty() {
                    String::new()
                } else {
                    format!(" Still to sign in: {}.", labels(&left))
                }
            )
        }
        _ => format!(
            "Signing in to the MCP server {} for {client} didn't work (request #{}): {}. The card stays open for the owner \
to try again.",
            request.name,
            request.id,
            sign_in.error.as_deref().unwrap_or("it didn't finish")
        ),
    };
    let told = tell(&request, &text, &sign_in.by);
    Ok((told.is_some() && request.lane.is_none()).then(|| PathBuf::from(&request.repo)))
}

/// Tell the agent: a Pons event in a main chat or General, a message in a
/// lane chat (when its agent takes them).
fn tell(r: &ConnectorRequest, text: &str, by: &str) -> Option<u64> {
    let root = Path::new(&r.repo);
    match &r.lane {
        None => super::send(
            root,
            &super::ChatSendOptions {
                text: text.to_owned(),
                from: Some(by.to_owned()),
                event: Some(CONNECTOR_SOURCE.to_owned()),
                ..Default::default()
            },
        )
        .ok()
        .map(|sent| sent.id),
        Some(lane) => crate::agent_chat::queue_note(root, lane, text, by)
            .ok()
            .flatten(),
    }
}

// ---------- reading ----------

/// A chat's requests for its status and cards: the open ones, then the
/// latest closed ones, oldest first. Only reads.
pub fn for_chat(root: &Path, lane: Option<&str>) -> Vec<ConnectorRequest> {
    let Ok(store) = read_store() else {
        return Vec::new();
    };
    let now = now_ms();
    let mut mine: Vec<ConnectorRequest> = store
        .requests
        .iter()
        .filter(|r| r.in_chat(root, lane))
        .map(|r| r.shown(now))
        .collect();
    let open = mine
        .iter()
        .filter(|r| r.status == RequestStatus::Open)
        .count();
    let room = SHOWN.saturating_sub(open);
    let closed = mine.len() - open;
    let mut skip = closed.saturating_sub(room);
    mine.retain(|r| {
        if skip > 0 && r.status != RequestStatus::Open {
            skip -= 1;
            false
        } else {
            true
        }
    });
    mine
}

/// One request by id. Only reads.
pub fn find(id: u64) -> Option<ConnectorRequest> {
    read_store()
        .ok()?
        .requests
        .into_iter()
        .find(|r| r.id == id)
        .map(|r| r.shown(now_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(clients: Vec<Client>, attempts: Vec<Attempt>) -> ConnectorRequest {
        ConnectorRequest {
            id: 1,
            name: "github".into(),
            clients,
            servers: Vec::new(),
            reason: "r".into(),
            repo: "/r".into(),
            lane: None,
            status: RequestStatus::Open,
            asked_by: "agent:main-chat".into(),
            created_at: 0,
            expires_at: 10,
            closed_at: None,
            closed_by: None,
            attempts,
        }
    }

    #[test]
    fn signed_in_counts_each_client_once() {
        let attempt = |client, state| Attempt {
            client,
            state,
            error: None,
            at: 1,
        };
        let r = request(
            vec![Client::Claude, Client::Codex],
            vec![
                attempt(Client::Claude, SignInState::Failed),
                attempt(Client::Claude, SignInState::SignedIn),
            ],
        );
        assert_eq!(r.signed_in(), vec![Client::Claude]);
        assert_eq!(r.shown(5).status, RequestStatus::Open);
        assert_eq!(r.shown(10).status, RequestStatus::Expired);
    }

    #[test]
    fn reasons_are_one_short_line() {
        assert_eq!(one_line(" a\n b\tc ", 300), "a b c");
        assert_eq!(one_line(&"x".repeat(400), 300).chars().count(), 300);
    }
}
