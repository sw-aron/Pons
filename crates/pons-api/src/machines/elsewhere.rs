//! General directs projects on the owner's other machines (L117, release B
//! part 2).
//!
//! General's tools name such a project with a reference,
//! `@machine:<machine>:<path there>` (the `path` `pons_general_status`
//! lists for it; the machine may also be given by name and the project by
//! its name there). What General may do there is little and fixed: message
//! the project's main chat ([`send_message`]), read that chat's log and
//! status ([`read`]), see every machine's projects ([`overview`]), and hear
//! from projects it watches or messaged (ponsd follows those machines'
//! events and asks for answers, [`check_reply`]).
//!
//! Only ponsd on the machine General lives on sends any of it, for General:
//! its socket hands these requests here, and nothing else does. `/v1/rpc`
//! refuses them, so another machine (and anything on it) can't use this
//! machine to reach a third; `pons mcp` and the CLI refuse references in
//! every run but General's; and run in-process (without ponsd) they fail.
//! Everything goes through [`super::rpc`], with its checks: the machine must
//! still be the one that's meant, by Tailscale's word, and one that isn't
//! kept out. Approvals are never sent: answering is the owner's click.

use std::collections::BTreeSet;
use std::time::Duration;

use pons_core::peers::{self, REMOTE_REPO};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::{Cache, Known, State, err, not_in, read_cache};
use crate::chat::general::{self, GENERAL_ID, WatchEvent, WatchedRepo};
use crate::chat::{ChatEntry, ChatSent, MessageTurn};

/// How long asking a machine for its projects' state may take.
const STATUS_TIMEOUT: Duration = Duration::from_secs(15);

/// The reads General may make of a project's chat elsewhere.
pub const READS: [&str; 2] = ["chat_log", "chat_status"];

/// What a run other than General is told.
pub const NOT_FOR_RUNS: &str = "Projects on your other computers are reached only by the General chat, on the computer it lives on.";

/// Without ponsd: only it sends to other machines for General.
pub const NEEDS_PONSD: &str = "Projects on your other computers are reached only through Pons's background service on the computer General lives on, and this request didn't go through it (is it running? `pons daemon status`).";

/// Over `/v1/rpc`.
pub const NOT_OVER_REMOTE: &str =
    "projects on other computers are directed only by General, on the computer it lives on";

/// Whether `repo` names a project on another machine.
pub fn is_reference(repo: &str) -> bool {
    repo.starts_with(REMOTE_REPO)
}

/// The reference to a project: its machine's id and its path there, as the
/// app writes it (the machine as a URI component).
pub fn reference(machine: &str, path: &str) -> String {
    let unreserved = |b: u8| b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b);
    let machine: String = machine
        .bytes()
        .map(|b| {
            if unreserved(b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!("{REMOTE_REPO}{machine}:{path}")
}

/// Whether this process serves the general chat's own run (`pons mcp` for
/// it, or a command it runs): not a lane agent's, not a repo chat's, not an
/// agent outside Pons. Only then do Pons's tools take a reference.
pub fn general_run() -> bool {
    use crate::chat::approvals::RunVars;
    matches!(RunVars::from_env(), Some(RunVars::Chat(root)) if general::is_general(&root))
}

/// The machine and the path in a reference (the app encodes the machine as
/// a URI component; ids need no encoding).
fn split(reference: &str) -> Option<(String, &str)> {
    let rest = reference.strip_prefix(REMOTE_REPO)?;
    let (machine, path) = rest.split_once(':')?;
    let machine = decode(machine)?;
    (!machine.is_empty() && !path.is_empty()).then_some((machine, path))
}

fn decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// The machine a reference names, by id.
pub fn machine_of(reference: &str) -> Option<String> {
    split(reference).map(|(m, _)| m)
}

/// A project on another machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Elsewhere {
    /// The machine's stable id.
    pub machine: String,
    pub machine_name: String,
    /// Its path there.
    pub path: String,
    /// Its name there.
    pub name: String,
}

impl Elsewhere {
    pub fn reference(&self) -> String {
        reference(&self.machine, &self.path)
    }

    /// As a watch and a sent message record it: `path` is the reference.
    pub fn watched_repo(&self) -> WatchedRepo {
        WatchedRepo {
            name: self.name.clone(),
            path: self.reference(),
            machine: Some(self.machine_name.clone()),
        }
    }
}

/// What a reference turns out to be.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A project on this machine: its path (or name) here.
    Here(String),
    Elsewhere(Elsewhere),
}

fn find<'a>(cache: &'a Cache, machine: &str) -> Result<&'a Known, String> {
    if let Some(m) = cache.machines.iter().find(|m| m.id == machine) {
        return Ok(m);
    }
    let named: Vec<&Known> = cache
        .machines
        .iter()
        .filter(|m| m.name.eq_ignore_ascii_case(machine))
        .collect();
    match named.as_slice() {
        [one] => Ok(one),
        [] => Err(format!(
            "no computer {machine:?} among yours (see pons_general_status)"
        )),
        _ => Err(format!(
            "several computers are called {machine:?}; use the `path` pons_general_status lists"
        )),
    }
}

/// What a reference names, from what ponsd last found (no machine is asked).
/// The machine may be its id or name, the project its path or name there.
pub fn resolve(reference: &str) -> Result<Target, String> {
    let (machine, project) = split(reference).ok_or_else(|| {
        format!("{reference:?} isn't a project on another computer: pass the `path` pons_general_status lists")
    })?;
    let cache = read_cache();
    let me = cache.me.as_ref();
    if super::is_this(&cache, &machine) || me.is_some_and(|m| m.name.eq_ignore_ascii_case(&machine))
    {
        return Ok(Target::Here(project.to_owned()));
    }
    let m = find(&cache, &machine)?;
    let repos: Vec<pons_core::registry::RepoEntry> = m
        .repos
        .iter()
        .filter_map(|r| serde_json::from_value::<crate::RepoListing>(r.clone()).ok())
        .map(|r| r.entry)
        .collect();
    let by_name: Vec<&pons_core::registry::RepoEntry> =
        repos.iter().filter(|r| r.name == project).collect();
    let repo = match repos.iter().find(|r| r.path == project) {
        Some(repo) => repo,
        None => match by_name.as_slice() {
            [one] => one,
            // Pons forgets what a machine it keeps away from has.
            [] => {
                return Err(kept_out(m)?.unwrap_or_else(|| {
                    format!(
                        "{} has no project {project:?} (see pons_general_status)",
                        m.name
                    )
                }));
            }
            _ => {
                return Err(format!(
                    "{} has several projects called {project:?}; pass the `path` pons_general_status lists",
                    m.name
                ));
            }
        },
    };
    Ok(Target::Elsewhere(Elsewhere {
        machine: m.id.clone(),
        machine_name: m.name.clone(),
        path: repo.path.clone(),
        name: repo.name.clone(),
    }))
}

/// That this machine is where General lives: only there does it direct
/// other machines' projects.
fn require_home(cache: &Cache) -> Result<(), String> {
    let Some(me) = cache.me.as_ref() else {
        return Err(
            "no other computers are connected, so General directs this computer's projects only"
                .into(),
        );
    };
    match super::general::home(cache)? {
        Some(home) if home.node == me.id => Ok(()),
        Some(home) => Err(format!(
            "General lives on {}: only it directs projects on your other computers",
            home.name
        )),
        None => Err(
            "each computer has its own General for now (where General lives isn't settled), so it directs this computer's projects only"
                .into(),
        ),
    }
}

/// Whether ponsd has found any other machine of the owner's (none: there's
/// nothing to ask it about).
pub fn any_other() -> bool {
    !read_cache().machines.is_empty()
}

/// Whether this machine is where General lives.
pub fn is_home() -> bool {
    require_home(&read_cache()).is_ok()
}

/// Why Pons keeps away from a machine, if it does.
fn kept_out(m: &Known) -> Result<Option<String>, String> {
    if m.state == State::Excluded {
        return Ok(Some(not_in(m)));
    }
    if peers::removed()
        .map_err(err)?
        .iter()
        .any(|r| r.node == m.id)
    {
        return Ok(Some(format!(
            "{} was removed from your paired devices, so Pons keeps away from it",
            m.name
        )));
    }
    Ok(None)
}

/// That General can reach the project now: this is its home, and the
/// machine is connected, not kept out, and has a Pons that knows about one
/// General. Nothing is sent otherwise, and nothing is kept to send later.
pub fn reachable(e: &Elsewhere) -> Result<(), String> {
    let cache = read_cache();
    require_home(&cache)?;
    let m = super::known(&cache, &e.machine)?;
    if let Some(why) = kept_out(&m)? {
        return Err(why);
    }
    if m.state != State::Connected {
        return Err(not_in(&m));
    }
    if !m.general.as_ref().is_some_and(|g| g.directed) {
        return Err(older(&m));
    }
    Ok(())
}

/// A machine whose Pons would take General's messages for the owner's own.
fn older(m: &Known) -> String {
    format!(
        "{} has an older Pons, so General can't direct its projects yet. Update it there first.",
        m.name
    )
}

/// The project a reference names, reachable now.
pub fn reachable_target(reference: &str) -> Result<Elsewhere, String> {
    match resolve(reference)? {
        Target::Here(path) => Err(format!(
            "that project is on this computer: pass its path here, {path:?}"
        )),
        Target::Elsewhere(e) => {
            reachable(&e)?;
            Ok(e)
        }
    }
}

/// Put a message in a project's main chat, as General
/// (`agent:general-chat`); that machine's ponsd runs it as it does a
/// person's. The text is already prefixed.
pub async fn send_message(e: &Elsewhere, text: &str, from: &str) -> Result<ChatSent, String> {
    reachable(e)?;
    let request = json!({ "method": "chat_send", "params": { "text": text, "from": from } });
    let sent = super::rpc(&e.machine, &e.path, &request).await?;
    serde_json::from_value(sent).map_err(|why| {
        format!(
            "{} took the message, but its answer wasn't understood here: {why}",
            e.machine_name
        )
    })
}

/// A read of a project's chat (`chat_log` or `chat_status`, nothing else).
pub async fn read(e: &Elsewhere, request: &Value) -> Result<Value, String> {
    let method = request["method"].as_str().unwrap_or_default();
    if !READS.contains(&method) {
        return Err(format!(
            "General only reads a chat's log and status on another computer, not {method:?}"
        ));
    }
    reachable(e)?;
    let mut only = json!({ "method": method });
    if let Some(params) = request.get("params").filter(|p| !p.is_null()) {
        only["params"] = params.clone();
    }
    super::rpc(&e.machine, &e.path, &only).await
}

/// Every other machine with its projects, for `pons_general_status`: each
/// project's `path` is the reference General passes as `repo`. A connected
/// machine is asked (all at once); for one that isn't, `error` says why and
/// its projects are the last known ones, without their chats. Machines Pons
/// keeps away from are listed with why, and none of their projects.
pub async fn overview() -> Result<Vec<MachineOverview>, String> {
    let cache = read_cache();
    // Alone: nothing to say.
    if cache.machines.is_empty() {
        return Ok(Vec::new());
    }
    require_home(&cache)?;
    let marks = general::marks();
    let mut out = Vec::new();
    let mut asking = JoinSet::new();
    for (i, m) in cache.machines.iter().enumerate() {
        let mut entry = MachineOverview {
            id: m.id.clone(),
            name: m.name.clone(),
            state: m.state,
            error: None,
            repos: Vec::new(),
        };
        if let Some(why) = kept_out(m)? {
            entry.error = Some(why);
        } else if m.state != State::Connected {
            entry.error = Some(not_in(m));
        } else if !m.general.as_ref().is_some_and(|g| g.directed) {
            entry.error = Some(older(m));
        } else {
            let id = m.id.clone();
            asking.spawn(async move {
                let request = json!({ "method": "general_status" });
                (
                    i,
                    super::rpc_within(&id, GENERAL_ID, &request, STATUS_TIMEOUT).await,
                )
            });
        }
        if entry.error.is_some() && entry.state != State::Excluded {
            entry.repos = known_repos(m, &marks);
        }
        out.push(entry);
    }
    while let Some(asked) = asking.join_next().await {
        let Ok((i, reply)) = asked else { continue };
        let machine = &cache.machines[i];
        match reply {
            Ok(status) => {
                let repos = status["repos"].as_array().cloned().unwrap_or_default();
                out[i].repos = repos
                    .into_iter()
                    .filter_map(|r| marked(machine, r, &marks))
                    .collect();
            }
            Err(why) => {
                out[i].error = Some(why);
                out[i].repos = known_repos(machine, &marks);
            }
        }
    }
    // A removed machine's projects aren't listed: Pons keeps away from it.
    let removed = peers::removed().map_err(err)?;
    for m in &mut out {
        if removed.iter().any(|r| r.node == m.id) {
            m.repos.clear();
        }
    }
    Ok(out)
}

/// A machine in [`overview`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MachineOverview {
    pub id: String,
    pub name: String,
    pub state: State,
    /// Why its projects' chats aren't shown (offline, kept out, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its projects, as `pons_general_status` shows this machine's: `path`
    /// is the reference to pass as `repo`, `path_there` its path there.
    pub repos: Vec<Value>,
}

/// One project from a machine's `general_status`, as General sees it.
fn marked(machine: &Known, mut repo: Value, marks: &general::Marks) -> Option<Value> {
    let there = repo["path"].as_str()?.to_owned();
    if there.is_empty() || is_reference(&there) {
        return None;
    }
    let reference = reference(&machine.id, &there);
    repo["path"] = reference.clone().into();
    repo["path_there"] = there.into();
    repo["machine"] = machine.name.clone().into();
    repo["watched"] = marks.watched.contains(&reference).into();
    repo["awaiting_reply"] = marks.awaiting.get(&reference).copied().into();
    Some(repo)
}

/// A machine's last known projects, without their chats.
fn known_repos(machine: &Known, marks: &general::Marks) -> Vec<Value> {
    machine
        .repos
        .iter()
        .filter_map(|r| serde_json::from_value::<crate::RepoListing>(r.clone()).ok())
        .filter_map(|r| {
            let repo = json!({
                "name": r.entry.name,
                "path": r.entry.path,
                "chat": null,
                "running_agents": [],
            });
            marked(machine, repo, marks)
        })
        .collect()
}

/// The machines whose events General wants: those of projects it watches
/// or has messaged and is waiting to hear from. None unless this machine is
/// General's home.
pub fn wanted() -> BTreeSet<String> {
    if !is_home() {
        return BTreeSet::new();
    }
    general::references()
        .iter()
        .filter_map(|r| machine_of(r))
        .collect()
}

/// Whether the message General sent (`id`) to a project elsewhere has been
/// answered, from that chat's log; once it has, the answer for General (only
/// once, however often this is asked).
pub async fn check_reply(reference: &str, id: u64) -> Result<Option<WatchEvent>, String> {
    let e = reachable_target(reference)?;
    let log = read(
        &e,
        &json!({ "method": "chat_log", "params": { "since": id } }),
    )
    .await?;
    let turn = turn_from_log(id, &log);
    let reference = reference.to_owned();
    tokio::task::spawn_blocking(move || {
        crate::progress::remember_remote_reply(&reference, id, &log)?;
        general::answered_elsewhere(&reference, id, turn)
    })
    .await
    .map_err(err)?
}

/// How the turn that took in message `id` went, from a `chat_log` reply
/// (entries after the message, and the chat's status). Entries this Pons
/// doesn't know are skipped.
fn turn_from_log(id: u64, log: &Value) -> MessageTurn {
    let status = &log["status"];
    let pending = status["queue"]
        .as_array()
        .is_some_and(|q| q.iter().any(|m| m["id"].as_u64() == Some(id)));
    let running = status["running"].as_bool().unwrap_or(false);
    let entries: Vec<ChatEntry> = log["entries"]
        .as_array()
        .map(|all| {
            all.iter()
                .filter_map(|e| serde_json::from_value(e.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    crate::chat::message_turn_in(id, pending, running, &entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_say_which_machine_and_where() {
        assert!(is_reference("@machine:nMini:/p/one"));
        assert!(!is_reference("/p/one"));
        assert_eq!(reference("nMini", "/p/one"), "@machine:nMini:/p/one");
        assert_eq!(reference("n:1 x", "/p"), "@machine:n%3A1%20x:/p");
        assert_eq!(
            split(&reference("n:1 x", "/p")),
            Some(("n:1 x".to_owned(), "/p"))
        );
        assert_eq!(
            split("@machine:nMini:/p/a:b"),
            Some(("nMini".to_owned(), "/p/a:b"))
        );
        // As the app writes it.
        assert_eq!(
            split("@machine:my%20mini:C:\\p"),
            Some(("my mini".to_owned(), "C:\\p"))
        );
        for bad in [
            "@machine:",
            "@machine:nMini",
            "@machine::/p",
            "@machine:nMini:",
            "@machine:%zz:/p",
        ] {
            assert_eq!(split(bad), None, "{bad}");
        }
        assert_eq!(machine_of("@machine:nMini:/p"), Some("nMini".into()));
    }

    #[test]
    fn a_turn_is_followed_in_another_machines_log() {
        let log = |entries: Value, queue: Value, running: bool| json!({ "entries": entries, "status": { "queue": queue, "running": running } });
        assert_eq!(
            turn_from_log(5, &log(json!([]), json!([{"id": 5}]), false)),
            MessageTurn::Pending
        );
        assert_eq!(
            turn_from_log(5, &log(json!([]), json!([]), true)),
            MessageTurn::Pending
        );
        let start = json!({"seq": 6, "ts": 1, "turn": 2, "kind": "turn_start", "messages": [5],
            "session_id": "s", "resumed": false});
        let unknown = json!({"seq": 7, "ts": 1, "turn": 2, "kind": "something_newer"});
        assert_eq!(
            turn_from_log(5, &log(json!([start, unknown]), json!([]), true)),
            MessageTurn::Pending
        );
        let end = serde_json::to_value(ChatEntry {
            seq: 8,
            ts: 1,
            turn: Some(2),
            line: None,
            entry: crate::chat::ChatEntryKind::TurnEnd {
                exit_code: Some(0),
                stopped: false,
                error: None,
                duration_ms: 1,
                usage: Default::default(),
                model: None,
                result: Some("all green".into()),
            },
        })
        .unwrap();
        match turn_from_log(5, &log(json!([start, unknown, end]), json!([]), false)) {
            MessageTurn::Ended { ok, result, .. } => {
                assert!(ok);
                assert_eq!(result.as_deref(), Some("all green"));
            }
            other => panic!("{other:?}"),
        }
        match turn_from_log(5, &log(json!([]), json!([]), false)) {
            MessageTurn::Ended { error, .. } => {
                assert!(error.unwrap().contains("dropped"));
            }
            other => panic!("{other:?}"),
        }
    }
}
