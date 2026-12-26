//! The general chat (L112): a main chat that isn't tied to one repo.
//!
//! It is the same chat as a repo's (the same runner, sessions, approvals,
//! `!` commands, attachments, Edit/Unsend, notifications), keyed to its own
//! workspace, `~/.pons/general` (`$PONS_HOME/general`), created on first
//! use. Clients name it with the reserved id [`GENERAL_ID`] (`@general`)
//! wherever a repo path goes (the request envelope's `repo`, `--general` on
//! `pons chat`, `repo: "@general"` on the MCP chat tools, the phone); the
//! workspace's own path works too. Its storage lives in `~/.pons/chat/` like
//! every chat's.
//!
//! What differs from a repo's chat:
//! - its system prompt ([`chat_general_prompt.md`](../chat_general_prompt.md)):
//!   it looks across the registered repos and passes `repo` to every Pons
//!   tool;
//! - a fresh session's briefing lists the registered repos (built here, not
//!   from one repo's state);
//! - it may edit inside its workspace and the registered repos' lanes
//!   directories; edits to a registered repo's main checkout are denied, as
//!   they are for a repo's chat;
//! - it has no lanes, landing or queued exit of its own, and its `!`
//!   commands run in the workspace (never `--lane`).
//!
//! **Watches.** The general chat is the top-level orchestrator over the
//! repos' main chats, but it hears nothing from them by default. Only when
//! the owner asks ("watch A and B, and decide based on Y") does it create a
//! [`Watch`] ([`watch`]: the repos and the owner's instructions, stored in
//! its `chat.json`). While a watch is on, ponsd delivers those repos'
//! notable events to it as `event` messages ([`notification_event`],
//! [`daemon_event`], [`deliver`]): agents finishing, checks failing,
//! protected-path approvals, landings, the landing queue failing, the repo
//! chat or its agents asking the owner something, a queued exit ending. It
//! may message those repo chats without asking ([`send`], from
//! `agent:general-chat`, the same path as a person's message); messaging
//! any other repo's chat asks the owner first. Watches end with
//! [`unwatch`] or when the general chat's session ends (end or reset).
//! It is not an agent layer: repo chats stay layer 1 of their repo, and the
//! general chat steers them only by messages. Approvals stay the owner's.
//!
//! **Other machines** (L117). On the machine General lives on, it directs the
//! owner's other machines' projects the same way, named by a reference
//! (`@machine:<id>:<path there>`, see `crate::machines::elsewhere`): watches
//! and sent messages record the reference as the repo's `path`. Sending and
//! reading there is ponsd's, which follows those machines' events for
//! watches and answers ([`machine_event`], [`answered_elsewhere`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use pons_core::notify::{Notification, NotifyKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::approvals::Decision;
use super::{
    ChatBriefing, ChatEntryKind, ChatSendOptions, ChatSent, ChatStatus, agents, ago_secs, chat_dir,
    latest_summary, now_ms, read_state, update,
};
use crate::machines::elsewhere::{self, Elsewhere, Target, is_reference};

/// The reserved id clients use for the general chat.
pub const GENERAL_ID: &str = "@general";

/// The general chat's agent name: it acts as `agent:general-chat[@model]`.
pub const GENERAL_AGENT: &str = "general-chat";

/// The general chat's system prompt (`{{workspace}}` is filled in).
pub(crate) const PROMPT: &str = include_str!("../chat_general_prompt.md");

/// Where the general chat's workspace is (not created).
pub fn dir() -> PathBuf {
    pons_core::registry::pons_home().join("general")
}

fn canonical(p: &Path) -> PathBuf {
    // Resolve the existing parent before the workspace exists as well.
    // Otherwise /var and /private/var can key a pending approval differently
    // when an owner's first write creates the directory on macOS.
    pons_platform::paths::canonicalize(p).unwrap_or_else(|_| {
        if let (Some(parent), Some(name)) = (p.parent(), p.file_name())
            && let Ok(parent) = pons_platform::paths::canonicalize(parent)
        {
            return parent.join(name);
        }
        p.to_owned()
    })
}

/// The workspace, created if it isn't there yet (canonical, so every
/// caller keys the chat the same way).
pub fn ensure() -> Result<PathBuf, String> {
    let dir = dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    Ok(canonical(&dir))
}

/// Whether `root` is the general chat's workspace.
pub fn is_general(root: &Path) -> bool {
    canonical(root) == canonical(&dir())
}

/// The general chat's workspace if `path` names it: [`GENERAL_ID`], or a
/// path inside the workspace that isn't itself in a Pons repo.
pub fn resolve(path: &Path) -> Option<PathBuf> {
    lookup(path)?;
    ensure().ok()
}

/// Passive clients may poll the legacy route before a chat has ever existed.
pub fn lookup(path: &Path) -> Option<PathBuf> {
    let root = canonical(&dir());
    (path.as_os_str() == GENERAL_ID
        || (canonical(path).starts_with(&root) && pons_engine::find_root(path).is_err()))
    .then_some(root)
}

/// When this machine's general chat was first used (unix milliseconds), by
/// its first turn. None: it hasn't been.
pub fn first_used() -> Result<Option<i64>, String> {
    let dir = dir();
    if !dir.is_dir() {
        return Ok(None);
    }
    let chat = chat_dir(&canonical(&dir));
    let state = match std::fs::read_to_string(chat.join("chat.json")) {
        Ok(text) => serde_json::from_str::<super::ChatState>(&text)
            .map_err(|e| format!("reading the general chat: {e}"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("reading the general chat: {e}")),
    };
    if state.turns == 0 && state.queue.is_empty() && state.running.is_none() {
        return Ok(None);
    }
    // Finished turns, oldest first, whatever session they were in.
    let finished = std::fs::File::open(chat.join("turns.jsonl"))
        .ok()
        .and_then(|f| {
            use std::io::BufRead as _;
            std::io::BufReader::new(f).lines().next()?.ok()
        })
        .and_then(|line| serde_json::from_str::<Value>(&line).ok())
        .and_then(|turn| turn["started_at"].as_i64())
        .map(|secs| secs * 1000);
    let at = finished
        .or_else(|| state.running.as_ref().map(|t| t.started_at))
        .or_else(|| state.queue.first().map(|m| m.at));
    Ok(Some(at.unwrap_or(state.created_at * 1000)))
}

/// Registered repos with their lanes directories (created).
fn repos() -> Vec<(pons_core::registry::RepoEntry, PathBuf, PathBuf)> {
    pons_core::registry::list()
        .unwrap_or_default()
        .into_iter()
        .map(|r| {
            let root = canonical(Path::new(&r.path));
            let lanes = super::lanes_dir(&root);
            (r, root, lanes)
        })
        .collect()
}

/// Directories the general chat may edit in: its workspace and every
/// registered repo's lanes directory.
pub(crate) fn edit_dirs(workspace: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![canonical(workspace)];
    dirs.extend(repos().into_iter().map(|(_, _, lanes)| lanes));
    dirs
}

/// Registered repos' main checkouts that hold no lanes (edits there are
/// denied).
pub(crate) fn main_checkouts() -> Vec<PathBuf> {
    repos()
        .into_iter()
        .filter(|(_, root, lanes)| !lanes.starts_with(root))
        .map(|(_, root, _)| root)
        .collect()
}

/// The general chat's policy for an edit to `path` (already resolved):
/// inside its workspace or a lanes directory, allowed; inside a
/// registered repo's main checkout, denied; elsewhere, `None` (the
/// approval mode decides).
pub(crate) fn edit_decision(workspace: &Path, path: &Path) -> Option<Decision> {
    if edit_dirs(workspace).iter().any(|d| path.starts_with(d)) {
        return Some(Decision::Allow);
    }
    if repos().iter().any(|(_, root, _)| path.starts_with(root)) {
        return Some(super::approvals::main_checkout_denied());
    }
    None
}

/// The system prompt for a turn.
pub(crate) fn prompt(workspace: &Path) -> String {
    PROMPT.replace("{{workspace}}", &workspace.to_string_lossy())
}

/// What a fresh general session is told: the last session's summary and
/// the registered repos.
pub fn briefing(root: &Path) -> ChatBriefing {
    let mut out = String::from(
        "# Briefing: Pons at the start of this session\n\n\
This is a fresh session of the general chat: you don't have the earlier transcript. Reconcile this \
snapshot with live state (`pons_repos`, `pons_agents`, `pons_lanes repo=...`) before acting on it.\n",
    );
    if let Some(last) = latest_summary(root) {
        out.push_str(&format!(
            "\n## Last session's summary (session {}, ended {})\n\n{}\n",
            last.id,
            ago_secs(last.ended_at.unwrap_or(0) / 1000),
            last.summary.as_deref().unwrap_or("").trim()
        ));
    }
    out.push_str(&super::decisions::briefing(root));
    out.push_str("\n## Registered repos\n\n");
    let repos = repos();
    if repos.is_empty() {
        out.push_str("None yet (the person adds them with `pons repos add` or in the app).\n");
    }
    for (r, root, _) in &repos {
        out.push_str(&format!(
            "- {} at {} (pass `repo: \"{}\"`)\n",
            r.name,
            root.display(),
            root.display()
        ));
    }
    let running = agents::running_runs();
    if !running.is_empty() {
        out.push_str("\n## Running agents\n\n");
        for a in &running {
            out.push_str(&format!(
                "- {} in {} ({}): {}\n",
                a.agent,
                a.lane,
                Path::new(&a.repo)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| a.repo.clone()),
                agents::clip(&a.task, 120)
            ));
        }
    }
    ChatBriefing { text: out }
}

// ---------- watches ----------

/// A project the general chat watches.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WatchedRepo {
    pub name: String,
    /// The repo root; for a project on another machine (L117), its
    /// reference, `@machine:<id>:<path there>`.
    pub path: String,
    /// The machine it's on, by name, when it's another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

impl WatchedRepo {
    /// Its name, and its machine's when it's another one.
    pub fn label(&self) -> String {
        match &self.machine {
            Some(machine) => format!("{} on {machine}", self.name),
            None => self.name.clone(),
        }
    }
}

/// How a repo is keyed in watches and sent messages: its canonical root, or
/// a reference to a project elsewhere as it is.
fn key(repo: &str) -> String {
    if is_reference(repo) {
        repo.to_owned()
    } else {
        canonical(Path::new(repo)).to_string_lossy().into_owned()
    }
}

/// An explicit, revocable watch (made on the owner's request): the general
/// chat gets these repos' notable events and may message their chats, to
/// act within `instructions`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Watch {
    pub id: u64,
    pub repos: Vec<WatchedRepo>,
    /// The owner's instructions: what to decide or do while watching.
    pub instructions: String,
    /// Who created it.
    pub by: String,
    /// Unix milliseconds.
    pub created_at: i64,
}

fn require_general(root: &Path) -> Result<(), String> {
    if is_general(root) {
        Ok(())
    } else {
        Err(format!(
            "this is the general chat's (repo \"{GENERAL_ID}\"), not a repo's"
        ))
    }
}

/// The registered repo `name_or_path` names (its name, or a path in it).
pub fn registered(name_or_path: &str) -> Result<WatchedRepo, String> {
    let repos = pons_core::registry::list().map_err(|e| e.to_string())?;
    let named: Vec<_> = repos.iter().filter(|r| r.name == name_or_path).collect();
    if let [one] = named.as_slice() {
        return Ok(WatchedRepo {
            name: one.name.clone(),
            path: canonical(Path::new(&one.path))
                .to_string_lossy()
                .into_owned(),
            machine: None,
        });
    }
    let unknown = || format!("{name_or_path:?} isn't a registered repo (see pons_repos)");
    // A registered root as given, else the repo a path is in (a lane, a
    // subdirectory).
    let given = canonical(Path::new(name_or_path));
    let root = if repos.iter().any(|r| canonical(Path::new(&r.path)) == given) {
        given
    } else {
        canonical(&pons_engine::find_root(Path::new(name_or_path)).map_err(|_| unknown())?)
    };
    repos
        .iter()
        .find(|r| canonical(Path::new(&r.path)) == root)
        .map(|r| WatchedRepo {
            name: r.name.clone(),
            path: root.to_string_lossy().into_owned(),
            machine: None,
        })
        .ok_or_else(unknown)
}

/// The project `repo` names: a registered repo here (its name or a path in
/// it), or one on another machine (a reference, L117), with where it is.
/// Asks no machine.
pub fn target(repo: &str) -> Result<(WatchedRepo, Option<Elsewhere>), String> {
    if !is_reference(repo) {
        return Ok((registered(repo)?, None));
    }
    match elsewhere::resolve(repo)? {
        Target::Here(path) => Ok((registered(&path)?, None)),
        Target::Elsewhere(e) => Ok((e.watched_repo(), Some(e))),
    }
}

fn person() -> String {
    pons_core::Actor::human(pons_platform::user_name()).to_string()
}

/// Start watching `repos` with the owner's `instructions`.
pub fn watch(
    root: &Path,
    repos: &[String],
    instructions: &str,
    by: Option<&str>,
) -> Result<Watch, String> {
    require_general(root)?;
    if repos.is_empty() {
        return Err("name at least one repo to watch".into());
    }
    let instructions = instructions.trim();
    if instructions.is_empty() {
        return Err("give the owner's instructions: what to decide or do while watching".into());
    }
    let mut resolved: Vec<WatchedRepo> = Vec::new();
    for r in repos {
        let (repo, there) = target(r)?;
        // Only where General lives, and only a machine it can hear from now.
        if let Some(e) = &there {
            elsewhere::reachable(e)?;
        }
        if !resolved.iter().any(|x| x.path == repo.path) {
            resolved.push(repo);
        }
    }
    let by = by.map(str::to_owned).unwrap_or_else(person);
    let (watch, _) = update(root, |chat| {
        chat.state.last_watch += 1;
        let watch = Watch {
            id: chat.state.last_watch,
            repos: resolved,
            instructions: instructions.to_owned(),
            by: by.clone(),
            created_at: now_ms(),
        };
        chat.state.watches.push(watch.clone());
        chat.push(
            None,
            None,
            ChatEntryKind::Notice {
                text: format!(
                    "watching {} (watch {}, by {by}): {}",
                    names(&watch.repos),
                    watch.id,
                    agents::clip(instructions, 300)
                ),
            },
        );
        Ok(watch)
    })?;
    Ok(watch)
}

fn names(repos: &[WatchedRepo]) -> String {
    repos
        .iter()
        .map(WatchedRepo::label)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Stop watching: one watch (`id`), some repos (from every watch), or all.
/// Returns the watches left.
pub fn unwatch(
    root: &Path,
    id: Option<u64>,
    repos: &[String],
    all: bool,
) -> Result<Vec<Watch>, String> {
    require_general(root)?;
    if !all && id.is_none() && repos.is_empty() {
        return Err("say which watch (id), which repos, or all".into());
    }
    let paths: Vec<String> = repos
        .iter()
        .map(|r| match target(r) {
            Ok((w, _)) => Ok(w.path),
            // Stopping needs no machine: one that's gone, as written.
            Err(_) if is_reference(r) => Ok(r.clone()),
            Err(e) => Err(e),
        })
        .collect::<Result<_, _>>()?;
    let (left, _) = update(root, |chat| {
        let before = chat.state.watches.clone();
        let watches = &mut chat.state.watches;
        if all {
            watches.clear();
        }
        if let Some(id) = id {
            if !watches.iter().any(|w| w.id == id) && !all {
                return Err(format!("no watch {id} (see pons_general_watches)"));
            }
            watches.retain(|w| w.id != id);
        }
        for w in watches.iter_mut() {
            w.repos.retain(|r| !paths.contains(&r.path));
        }
        watches.retain(|w| !w.repos.is_empty());
        let stopped: Vec<String> = before
            .iter()
            .flat_map(|w| &w.repos)
            .filter(|r| {
                !chat
                    .state
                    .watches
                    .iter()
                    .any(|w| w.repos.iter().any(|x| x.path == r.path))
            })
            .map(WatchedRepo::label)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if before != chat.state.watches {
            chat.push(
                None,
                None,
                ChatEntryKind::Notice {
                    text: if stopped.is_empty() {
                        "watches changed".to_owned()
                    } else {
                        format!("stopped watching {}", stopped.join(", "))
                    },
                },
            );
        }
        Ok(chat.state.watches.clone())
    })?;
    Ok(left)
}

/// The general chat's state, if it has been used (never created here).
fn state() -> Option<(PathBuf, super::ChatState)> {
    let dir = dir();
    if !dir.is_dir() {
        return None;
    }
    let root = canonical(&dir);
    let chat = chat_dir(&root);
    chat.join("chat.json")
        .exists()
        .then(|| (root.clone(), read_state(&chat, &root)))
}

/// `pons general watches`: the general chat's watches.
pub fn list(root: &Path) -> Result<Vec<Watch>, String> {
    require_general(root)?;
    Ok(read_state(&chat_dir(root), root).watches)
}

/// The watches on now.
pub fn watches() -> Vec<Watch> {
    state().map(|(_, s)| s.watches).unwrap_or_default()
}

/// Whether any watch includes the repo `name_or_path` names (here or, by
/// reference, on another machine).
pub fn is_watched(name_or_path: &str) -> bool {
    let Ok((repo, _)) = target(name_or_path) else {
        return false;
    };
    watches()
        .iter()
        .any(|w| w.repos.iter().any(|r| r.path == repo.path))
}

/// The general chat's workspace and current session, if a watch includes
/// the repo at `root` (failure alerts, #244).
pub(crate) fn watching_session(root: &str) -> Option<(PathBuf, u64)> {
    let (general, state) = state()?;
    (!watching(&state, root).is_empty()).then(|| (general, state.session_number()))
}

/// The watches that include the repo at `root` (or a reference).
fn watching(state: &super::ChatState, root: &str) -> Vec<Watch> {
    let root = key(root);
    state
        .watches
        .iter()
        .filter(|w| w.repos.iter().any(|r| r.path == root))
        .cloned()
        .collect()
}

/// `pons general send`: what was sent where.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneralSent {
    /// The repo whose chat got the message.
    pub repo: WatchedRepo,
    /// Whether the repo is watched (otherwise the owner asked for this one).
    pub watched: bool,
    #[serde(flatten)]
    pub sent: ChatSent,
}

/// Message a repo's main chat from the general chat (the same path as a
/// person's message, `from` `agent:general-chat`). Its answer comes back to
/// the general chat as an event. A caller must then start the repo chat's
/// runner.
pub fn send(
    root: &Path,
    repo: &str,
    text: &str,
    from: Option<&str>,
) -> Result<GeneralSent, String> {
    require_general(root)?;
    let (from, text) = message(from, text)?;
    // Another machine's project: only ponsd sends there, which takes these
    // before they get here (`crate::machines::elsewhere`).
    if is_reference(repo) {
        return Err(elsewhere::NEEDS_PONSD.into());
    }
    let target = registered(repo)?;
    let session = session(root)?;
    // The owner's say is checked where every message is queued
    // ([`check_message`]), so this path and an ordinary `chat_send` get the
    // same check.
    let sent = super::send(
        Path::new(&target.path),
        &ChatSendOptions {
            text,
            from: Some(from),
            ..Default::default()
        },
    )?;
    record_sent(root, target, sent, session)
}

/// What a message from the general chat starts with in a repo's chat.
pub const FROM_GENERAL: &str = "[From the general chat] ";

/// Whether `from` is the general chat's agent (`agent:general-chat` or
/// `agent:general-chat@<model>`).
pub fn is_general_agent(from: &str) -> bool {
    from.parse::<pons_core::Actor>()
        .is_ok_and(|a| a.kind != pons_core::ActorKind::Human && a.name == GENERAL_AGENT)
}

/// What let a message to the chat at a root through, to give back if it
/// isn't queued after all ([`give_back`]).
#[derive(Debug)]
#[must_use]
pub struct Checked(Option<(PathBuf, Grant)>);

/// The check [`super::send`] makes before it queues anything (L112, L117):
/// a message from the general chat (`from` is its agent) to a project's chat
/// goes only as [`authorize`] says (a watch includes the project, or the
/// owner allowed this message). Not checked: anyone else's message, a Pons
/// event, the general chat's own chat, and a message the machine General
/// lives on relayed (`general_relay`), which was checked there before it was
/// sent. With no general chat here there's no watch and no yes: refused,
/// and nothing is made.
pub(crate) fn check_message(
    root: &Path,
    from: &str,
    options: &ChatSendOptions,
) -> Result<Checked, String> {
    if options.event.is_some()
        || options.general_relay
        || !is_general_agent(from)
        || is_general(root)
    {
        return Ok(Checked(None));
    }
    let path = canonical(root).to_string_lossy().into_owned();
    let target = registered(&path).unwrap_or_else(|_| WatchedRepo {
        name: root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone()),
        path,
        machine: None,
    });
    let Some((general, _)) = state() else {
        return Err(not_allowed(&target));
    };
    let text = options.text.trim();
    let text = text.strip_prefix(FROM_GENERAL).unwrap_or(text);
    let grant = authorize(&general, &target, text, from)?;
    Ok(Checked(Some((general, grant))))
}

/// Give back what [`check_message`] used up: the message wasn't queued.
pub(crate) fn give_back(checked: Checked) {
    if let Checked(Some((general, grant))) = checked {
        release(&general, grant);
    }
}

fn not_allowed(target: &WatchedRepo) -> String {
    format!(
        "{} isn't watched, and the owner hasn't allowed this message: the general chat messages \
an unwatched project only when the owner says yes. Use pons_general_send (the owner is asked to allow \
it), or ask the owner to watch the project",
        target.label()
    )
}

/// The tool the owner allows a message from the general chat under.
pub const SEND_TOOL: &str = "mcp__pons__pons_general_send";
/// How long the owner's yes to one message holds.
const GRANT_MS: i64 = 10 * 60 * 1000;

/// The general chat's current session (its number).
pub fn session(root: &Path) -> Result<u64, String> {
    require_general(root)?;
    Ok(read_state(&chat_dir(root), root).session.max(1))
}

/// What let a message from the general chat through ([`authorize`]): the
/// owner's yes to it (that approval, used up), or nothing to use up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct Grant(Option<u64>);

/// Whether the general chat may send `text` to `target`'s chat now, before
/// anything is sent, by any path: [`check_message`] asks it where every
/// message to this machine's chats is queued, and ponsd before it relays one
/// to another machine's project. A person's message always; the
/// general chat's when a watch includes the project, or when the owner
/// allowed this message in this session (an allowed `pons_general_send`
/// approval for this project and text, answered in the last minutes and
/// not used yet: it's used up here), or always allowed it this session.
/// `from` as [`message`] returns it; `text` as the general chat wrote it.
pub fn authorize(
    root: &Path,
    target: &WatchedRepo,
    text: &str,
    from: &str,
) -> Result<Grant, String> {
    require_general(root)?;
    let person = from
        .parse::<pons_core::Actor>()
        .is_ok_and(|a| a.kind == pons_core::ActorKind::Human);
    if person {
        return Ok(Grant(None));
    }
    let text = text.trim();
    let (grant, _) = update(root, |chat| {
        let state = &mut chat.state;
        if !watching(state, &target.path).is_empty()
            || state.always_allow.iter().any(|t| t == SEND_TOOL)
        {
            return Ok(Grant(None));
        }
        let now = now_ms();
        let since = state.session_started_at;
        let found = state.approvals.iter_mut().find(|a| {
            a.tool == SEND_TOOL
                && a.status == super::approvals::ApprovalStatus::Allowed
                && a.used_at.is_none()
                && a.created_at >= since
                && a.answered_at.is_some_and(|at| now - at <= GRANT_MS)
                && a.input
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    == Some(text)
                && a.input
                    .get("repo")
                    .and_then(Value::as_str)
                    .is_some_and(|repo| same_project(repo, &target.path))
        });
        match found {
            Some(approval) => {
                approval.used_at = Some(now);
                Ok(Grant(Some(approval.id)))
            }
            None => Err(not_allowed(target)),
        }
    })?;
    Ok(grant)
}

/// Whether `repo` (as the general chat named it) is the project at `path`.
fn same_project(repo: &str, path: &str) -> bool {
    repo == path || target(repo).is_ok_and(|(t, _)| t.path == path)
}

/// Give back the owner's yes ([`authorize`]): the message didn't go.
pub fn release(root: &Path, grant: Grant) {
    let Grant(Some(id)) = grant else {
        return;
    };
    let _ = update(root, |chat| {
        if let Some(a) = chat.state.approvals.iter_mut().find(|a| a.id == id) {
            a.used_at = None;
        }
        Ok(())
    });
}

/// Who a message from the general chat is from (it or a person, never
/// another agent), and its text as the repo chat gets it.
pub fn message(from: Option<&str>, text: &str) -> Result<(String, String), String> {
    let from = from
        .map(str::to_owned)
        .unwrap_or_else(|| format!("agent:{GENERAL_AGENT}"));
    let actor: pons_core::Actor = from.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != pons_core::ActorKind::Human && actor.name != GENERAL_AGENT {
        return Err(format!(
            "only the general chat or a person sends this, not {from}"
        ));
    }
    if text.trim().is_empty() {
        return Err("the message is empty".into());
    }
    Ok((from, format!("{FROM_GENERAL}{}", text.trim())))
}

/// Note a message sent to a repo's chat (`target`, here or elsewhere) as
/// awaiting its answer, if the general chat is still in `session`, the one
/// that sent it ([`session`], taken before sending). Replies end with the
/// session that sent the message (L112): after a reset or end meanwhile,
/// nothing waits for this answer.
pub fn record_sent(
    root: &Path,
    target: WatchedRepo,
    sent: ChatSent,
    session: u64,
) -> Result<GeneralSent, String> {
    require_general(root)?;
    let id = sent.id;
    let path = target.path.clone();
    let (watched, _) = update(root, |chat| {
        if chat.state.session.max(1) == session {
            chat.state.awaiting.insert(path.clone(), id);
            let message = sent.status.queue.iter().find(|m| m.id == id);
            chat.state.progress_awaited.insert(
                path.clone(),
                super::progress::Awaited {
                    id,
                    at: if is_reference(&path) {
                        now_ms()
                    } else {
                        message.map_or_else(now_ms, |m| m.at)
                    },
                    activity: None,
                    source_activity_at: None,
                    what: format!(
                        "{} · message {}{}",
                        target.label(),
                        id,
                        message
                            .map(|m| format!(
                                " · {}",
                                m.text
                                    .trim_start_matches(FROM_GENERAL)
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                                    .chars()
                                    .take(160)
                                    .collect::<String>()
                            ))
                            .unwrap_or_default()
                    ),
                },
            );
        }
        Ok(!watching(&chat.state, &path).is_empty())
    })?;
    Ok(GeneralSent {
        repo: target,
        watched,
        sent,
    })
}

/// One repo in [`overview`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoOverview {
    pub name: String,
    pub path: String,
    /// Whether a watch includes it.
    pub watched: bool,
    /// Its main chat (running, queue, pending approvals, exit, ...); `None`
    /// if it was never used.
    pub chat: Option<ChatStatus>,
    /// Agents running in its lanes.
    pub running_agents: Vec<agents::AgentRun>,
    /// A message from the general chat its chat hasn't answered yet.
    pub awaiting_reply: Option<u64>,
    /// Secret requests (L120) waiting for the owner in any of its chats,
    /// its lane agents' too (`chat` has only the main chat's): names and
    /// reasons, never values. The owner fills them in from the app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_secret_requests: Vec<super::secrets::SecretRequest>,
}

/// `pons general status`: every registered repo's chat and agents, and the
/// watches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Overview {
    #[serde(default)]
    pub progress: Vec<super::progress::Progress>,
    pub repos: Vec<RepoOverview>,
    pub watches: Vec<Watch>,
    /// The owner's other machines and their projects (L117), for the general
    /// chat on the machine it lives on: added by its tools, which ask ponsd
    /// (`GeneralMachines`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machines: Vec<elsewhere::MachineOverview>,
    /// Why the other machines aren't in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machines_error: Option<String>,
}

/// What the general chat has marked: the repos it watches and the messages
/// it awaits answers to, by key.
#[derive(Debug, Default)]
pub struct Marks {
    pub watched: BTreeSet<String>,
    pub awaiting: BTreeMap<String, u64>,
}

/// The general chat's [`Marks`] now.
pub fn marks() -> Marks {
    let Some((_, state)) = state() else {
        return Marks::default();
    };
    Marks {
        watched: state
            .watches
            .iter()
            .flat_map(|w| w.repos.iter().map(|r| r.path.clone()))
            .collect(),
        awaiting: state.awaiting,
    }
}

/// The projects on other machines the general chat watches or awaits an
/// answer from, by reference.
pub fn references() -> BTreeSet<String> {
    let marks = marks();
    marks
        .watched
        .into_iter()
        .chain(marks.awaiting.into_keys())
        .filter(|r| is_reference(r))
        .collect()
}

/// The messages the general chat awaits answers to on another machine
/// (`machine`'s, or every one's): references and ids.
pub fn awaiting_elsewhere(machine: Option<&str>) -> Vec<(String, u64)> {
    marks()
        .awaiting
        .into_iter()
        .filter(|(r, _)| {
            is_reference(r)
                && machine.is_none_or(|m| elsewhere::machine_of(r).as_deref() == Some(m))
        })
        .collect()
}

pub fn overview(root: &Path) -> Result<Overview, String> {
    require_general(root)?;
    let state = read_state(&chat_dir(root), root);
    let running = agents::running_runs();
    let secrets = super::secrets::open_all();
    let repos = repos()
        .into_iter()
        .map(|(r, path, _)| {
            let key = path.to_string_lossy().into_owned();
            let used = chat_dir(&path).join("chat.json").exists();
            RepoOverview {
                name: r.name,
                watched: !watching(&state, &key).is_empty(),
                chat: used.then(|| super::status(&path)),
                running_agents: running
                    .iter()
                    .filter(|a| canonical(Path::new(&a.repo)) == path)
                    .cloned()
                    .collect(),
                awaiting_reply: state.awaiting.get(&key).copied(),
                open_secret_requests: secrets
                    .iter()
                    .filter(|s| s.is_for(&path))
                    .cloned()
                    .collect(),
                path: key,
            }
        })
        .collect();
    Ok(Overview {
        progress: super::progress::collect(&state, &super::progress::settings(), now_ms()),
        repos,
        watches: state.watches,
        machines: Vec::new(),
        machines_error: None,
    })
}

// ---------- events for watches ----------

/// Something in a watched repo (or an answer to a message the general chat
/// sent) for the general chat.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchEvent {
    /// The general session that requested this event. Batching must not
    /// carry a late reply or watch event into another session.
    pub session: u64,
    /// The repo root.
    pub repo: String,
    pub kind: String,
    pub text: String,
}

/// Notification kinds a watch delivers.
const WATCHED_KINDS: [NotifyKind; 5] = [
    NotifyKind::AgentFinished,
    NotifyKind::ChecksFailed,
    NotifyKind::ApprovalNeeded,
    NotifyKind::Landed,
    NotifyKind::QueueFailed,
];

fn line(n: &Notification) -> String {
    let mut text = n.title.clone();
    if !n.body.trim().is_empty() {
        text.push_str(": ");
        text.push_str(n.body.trim());
    }
    text
}

/// A repo notification for the general chat, if a watch includes its repo.
pub fn notification_event(n: &Notification) -> Option<WatchEvent> {
    if !WATCHED_KINDS.contains(&n.kind) {
        return None;
    }
    let (_, state) = state()?;
    if watching(&state, &n.repo).is_empty() {
        return None;
    }
    Some(WatchEvent {
        session: state.session_number(),
        repo: n.repo.clone(),
        kind: n.kind.as_str().to_owned(),
        text: line(n),
    })
}

/// A ponsd event (`/v1/events`) for the general chat: a watched repo's chat
/// or agent asking the owner something, its queued exit ending, or a repo
/// chat answering a message the general chat sent (watched or not).
pub fn daemon_event(event: &Value) -> Option<WatchEvent> {
    let repo = event["repo"].as_str()?;
    if is_general(Path::new(repo)) {
        return None;
    }
    let (general, state) = state()?;
    let watched = !watching(&state, repo).is_empty();
    match (event["type"].as_str()?, event["event"].as_str()) {
        ("chat", Some("approval_request")) if watched => {
            let a = &event["approval"];
            let who = match (a["requester"].as_str(), a["lane"].as_str()) {
                (Some("agent"), Some(lane)) => format!("the agent in {lane}"),
                _ => "its main chat".to_owned(),
            };
            let what = if a["category"] == "question" {
                "has a question for the owner"
            } else {
                "asks the owner to allow"
            };
            Some(WatchEvent {
                session: state.session_number(),
                repo: repo.to_owned(),
                kind: "chat_approval".into(),
                text: format!(
                    "{who} {what}: {} (the owner answers it, not you)",
                    agents::clip(a["summary"].as_str().unwrap_or("something"), 200)
                ),
            })
        }
        // Another machine's turn is followed in its log, by ponsd
        // ([`answered_elsewhere`]).
        ("chat", Some("entry")) if event["entry"]["kind"] == "turn_end" && !is_reference(repo) => {
            let key = key(repo);
            let id = *state.awaiting.get(&key)?;
            // Follow the actual message, including unsend/reset/stop, as
            // CLI --wait does. An unrelated turn ending isn't its answer.
            let super::MessageTurn::Ended { error, result, .. } =
                super::message_turn(Path::new(&key), id)
            else {
                return None;
            };
            let _ = update(&general, |chat| {
                if chat.state.awaiting.get(&key) == Some(&id) {
                    chat.state.awaiting.remove(&key);
                    chat.state.progress_awaited.remove(&key);
                }
                Ok(())
            });
            Some(reply_event(
                state.session_number(),
                key,
                id,
                error.as_deref(),
                result.as_deref(),
            ))
        }
        ("exit", _) if watched => {
            let exit = &event["exit"];
            let phase = exit["phase"].as_str()?;
            if !matches!(phase, "done" | "failed") {
                return None;
            }
            let how = match (phase, exit["outcome"].as_str()) {
                ("failed", _) => "failed".to_owned(),
                (_, Some(outcome)) => format!("is done ({outcome})"),
                _ => "is done".to_owned(),
            };
            Some(WatchEvent {
                session: state.session_number(),
                repo: repo.to_owned(),
                kind: "exit".into(),
                text: format!("the queued exit {how}"),
            })
        }
        _ => None,
    }
}

fn reply_event(
    session: u64,
    repo: String,
    id: u64,
    error: Option<&str>,
    result: Option<&str>,
) -> WatchEvent {
    let answer = result
        .map(|r| agents::clip(r.trim(), 1500))
        .unwrap_or_else(|| match error {
            Some(e) if !e.is_empty() => format!("(the turn failed: {e})"),
            _ => format!("(no answer text; read it with pons_chat_log repo={repo})"),
        });
    WatchEvent {
        session,
        repo,
        kind: "chat_reply".into(),
        text: format!("its main chat answered your message {id}: {answer}"),
    }
}

/// An event from another machine's `/v1/events` (`machine`, by id) for the
/// general chat, as [`notification_event`] and [`daemon_event`] make them
/// for this machine's: the project is named by its reference. A turn ending
/// there isn't one: answers are read from its log ([`answered_elsewhere`]).
pub fn machine_event(machine: &str, event: &Value) -> Option<WatchEvent> {
    let there = event["repo"].as_str()?;
    if there.is_empty() || there == GENERAL_ID || is_reference(there) {
        return None;
    }
    let mut event = event.clone();
    event["repo"] = elsewhere::reference(machine, there).into();
    match event["type"].as_str()? {
        "notification" => notification_event(&serde_json::from_value(event).ok()?),
        "chat" | "exit" => daemon_event(&event),
        _ => None,
    }
}

/// The answer to a message the general chat sent to a project elsewhere
/// (`reference`, message `id`), once its turn ended there, as an event. Only
/// the first look that finds it gets it.
pub(crate) fn answered_elsewhere(
    reference: &str,
    id: u64,
    turn: super::MessageTurn,
) -> Result<Option<WatchEvent>, String> {
    let super::MessageTurn::Ended { error, result, .. } = turn else {
        return Ok(None);
    };
    let Some((root, _)) = state() else {
        return Ok(None);
    };
    let (session, _) = update(&root, |chat| {
        if chat.state.awaiting.get(reference) != Some(&id) {
            return Ok(None);
        }
        chat.state.awaiting.remove(reference);
        chat.state.progress_awaited.remove(reference);
        Ok(Some(chat.state.session_number()))
    })?;
    Ok(session.map(|session| {
        reply_event(
            session,
            reference.to_owned(),
            id,
            error.as_deref(),
            result.as_deref(),
        )
    }))
}

/// Hand a batch of watch events to the general chat as one `event` message
/// (with the watches' instructions). Events for repos no longer watched are
/// dropped, except answers to its own messages. The caller starts a runner.
pub fn deliver(events: &[WatchEvent]) -> Result<Option<(PathBuf, ChatSent)>, String> {
    let Some((root, state)) = state() else {
        return Ok(None);
    };
    let settings = super::events::settings(&root);
    let events: Vec<&WatchEvent> = events
        .iter()
        .filter(|e| {
            e.kind != super::failures::KIND || (settings.enabled && settings.failures.enabled)
        })
        .filter(|e| e.session == state.session_number())
        .filter(|e| e.kind == "chat_reply" || !watching(&state, &e.repo).is_empty())
        .collect();
    if events.is_empty() || super::events::chain_paused(&root)? {
        return Ok(None);
    }
    let name = |repo: &str| {
        if is_reference(repo) {
            return match elsewhere::resolve(repo) {
                Ok(Target::Elsewhere(e)) => e.watched_repo().label(),
                _ => repo.to_owned(),
            };
        }
        let repo = canonical(Path::new(repo));
        repos()
            .into_iter()
            .find(|(_, p, _)| *p == repo)
            .map(|(r, _, _)| r.name)
            .unwrap_or_else(|| repo.display().to_string())
    };
    let mut text = String::from("From the projects you're watching:");
    for e in &events {
        text.push_str(&format!("\n- {}: {}", name(&e.repo), e.text));
    }
    let involved: Vec<&Watch> = state
        .watches
        .iter()
        .filter(|w| {
            events
                .iter()
                .any(|e| w.repos.iter().any(|r| key(&e.repo) == r.path))
        })
        .collect();
    if !involved.is_empty() {
        text.push_str("\n\nThe owner's instructions:");
        for w in involved {
            text.push_str(&format!(
                "\n- watch {} ({}): {}",
                w.id,
                names(&w.repos),
                w.instructions
            ));
        }
    }
    let kinds: BTreeSet<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    let sent = super::send(
        &root,
        &ChatSendOptions {
            text,
            from: Some(super::events::EVENT_SENDER.to_owned()),
            event: Some(kinds.into_iter().collect::<Vec<_>>().join(",")),
            ..Default::default()
        },
    )?;
    Ok(Some((root, sent)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_the_reserved_id_and_the_workspace() {
        let _general = crate::chat::tests::general_lock();
        crate::chat::tests::temp_home();
        assert!(resolve(Path::new("/definitely/not/general")).is_none());
        let ws = resolve(Path::new(GENERAL_ID)).expect("the id resolves");
        assert!(ws.is_dir(), "created on first use");
        assert!(is_general(&ws));
        assert_eq!(resolve(&ws), Some(ws.clone()));
        let sub = ws.join("notes");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(resolve(&sub), Some(ws.clone()));
        let text = briefing(&ws).text;
        assert!(text.contains("Registered repos"), "{text}");
    }

    /// Watches (L112): nothing reaches the general chat from an unwatched
    /// repo; a watch delivers its events with the instructions and lets it
    /// message that repo's chat without asking; unwatching stops both.
    #[test]
    fn watches_route_events_and_messages() {
        let _general = crate::chat::tests::general_lock();
        use crate::chat::approvals::{Requester, decide};
        use serde_json::json;
        let home = crate::chat::tests::temp_home();
        let repo = home.join("watched-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo = canonical(&repo);
        crate::chat::tests::register(&repo, "wr");
        let ws = ensure().unwrap();
        crate::chat::open(&ws, None).unwrap();
        let path = repo.to_string_lossy().into_owned();
        let landed = Notification {
            completion_id: None,
            kind: NotifyKind::Landed,
            repo: path.clone(),
            repo_name: "wr".into(),
            lane: Some("fix".into()),
            title: "fix landed".into(),
            body: String::new(),
        };
        let chat = Requester::Chat {
            lanes_dir: ws.clone(),
        };
        let may_send = |repo: &str| {
            decide(
                &ws,
                &chat,
                "mcp__pons__pons_general_send",
                &json!({ "repo": repo, "message": "hi" }),
                &[],
            )
        };
        assert!(notification_event(&landed).is_none(), "not watched");
        assert_eq!(may_send("wr"), Decision::Ask);
        // A project on another machine (L117) too, whether or not it's known.
        assert_eq!(may_send("@machine:nOther:/p"), Decision::Ask);
        assert!(send(&ws, "@machine:nOther:/p", "hi", None).is_err());

        let w = watch(&ws, &["wr".into()], "land green lanes", Some("human:me")).unwrap();
        assert!(!crate::chat::status(&ws).history_only);
        assert_eq!(w.repos[0].path, path);
        assert!(is_watched("wr") && is_watched(&path));
        assert_eq!(crate::chat::status(&ws).watches.len(), 1);
        assert_eq!(may_send("wr"), Decision::Allow);
        // Only the general chat uses these tools.
        let repo_chat = Requester::Chat {
            lanes_dir: repo.clone(),
        };
        assert!(matches!(
            decide(
                &repo,
                &repo_chat,
                "mcp__pons__pons_general_send",
                &json!({ "repo": "wr" }),
                &[]
            ),
            Decision::Deny(_)
        ));

        let event = notification_event(&landed).expect("watched");
        assert_eq!(event.kind, "landed");
        // A low-cardinality kind (the lane being ready) isn't delivered.
        let ready = Notification {
            kind: NotifyKind::LaneReady,
            ..landed.clone()
        };
        assert!(notification_event(&ready).is_none());
        let asked = daemon_event(&json!({
            "type": "chat", "event": "approval_request", "repo": path,
            "approval": { "category": "question", "requester": "chat", "summary": "ask: ship it?" },
        }))
        .expect("approval requests in watched repos");
        assert!(
            asked.text.contains("the owner answers it"),
            "{}",
            asked.text
        );
        let exit = daemon_event(
            &json!({ "type": "exit", "repo": path, "exit": { "phase": "done", "outcome": "finish" } }),
        );
        assert_eq!(exit.map(|e| e.kind), Some("exit".to_owned()));

        let (root, sent) = deliver(&[event, asked]).unwrap().expect("delivered");
        assert_eq!(root, ws);
        let status = crate::chat::status(&ws);
        let message = status.queue.iter().find(|m| m.id == sent.id).unwrap();
        assert!(message.text.contains("wr: fix landed"), "{}", message.text);
        assert!(
            message.text.contains("land green lanes"),
            "{}",
            message.text
        );

        // A message to the repo's chat; its answer comes back once.
        let gs = send(&ws, "wr", "status?", None).unwrap();
        assert!(gs.watched);
        let queued = crate::chat::status(&repo);
        let msg = queued.queue.iter().find(|m| m.id == gs.sent.id).unwrap();
        assert_eq!(msg.from, "agent:general-chat");
        assert!(msg.text.starts_with("[From the general chat]"));
        let end = json!({ "type": "chat", "event": "entry", "repo": path,
                          "entry": { "kind": "turn_end", "result": "all green" } });
        assert!(daemon_event(&end).is_none(), "still queued");
        crate::chat::update(&repo, |c| {
            c.state.queue.clear();
            c.push(
                Some(1),
                None,
                ChatEntryKind::TurnInput {
                    messages: vec![gs.sent.id],
                },
            );
            c.push(
                Some(1),
                None,
                ChatEntryKind::TurnEnd {
                    exit_code: Some(0),
                    stopped: false,
                    error: None,
                    duration_ms: 1,
                    usage: Default::default(),
                    model: None,
                    result: Some("all green".into()),
                },
            );
            Ok(())
        })
        .unwrap();
        let reply = daemon_event(&end).expect("answered");
        assert!(reply.text.contains("all green"), "{}", reply.text);
        assert!(daemon_event(&end).is_none(), "delivered once");
        assert!(send(&ws, "wr", "x", Some("agent:main-chat")).is_err());

        let left = unwatch(&ws, None, &["wr".into()], false).unwrap();
        assert!(left.is_empty());
        assert!(notification_event(&landed).is_none());
        assert_eq!(may_send("wr"), Decision::Ask);
        assert!(watch(&ws, &["nope".into()], "x", None).is_err());
        assert!(watch(&ws, &["wr".into()], " ", None).is_err());

        // An unwatched send still belongs to the current session. Reset
        // must not let its eventual reply wake the next session.
        let sent = send(&ws, "wr", "one last question", Some("human:me")).unwrap();
        assert!(!sent.watched);
        assert!(!read_state(&chat_dir(&ws), &ws).awaiting.is_empty());
        super::super::reset(&ws).unwrap();
        assert!(read_state(&chat_dir(&ws), &ws).awaiting.is_empty());
        assert!(
            super::super::status(&ws)
                .queue
                .iter()
                .all(|m| m.source != "event")
        );
        crate::chat::update(&repo, |c| {
            c.state.queue.clear();
            Ok(())
        })
        .unwrap();
        assert!(daemon_event(&end).is_none(), "old session's reply");
        assert!(
            deliver(&[reply]).unwrap().is_none(),
            "buffered reply from an old session"
        );

        // Dropping a sent message must not report a later turn as its answer.
        let sent = send(&ws, "wr", "cancel me", Some("human:me")).unwrap();
        super::super::unsend(&repo, sent.sent.id, None).unwrap();
        let dropped = daemon_event(&end).expect("report the dropped message");
        assert!(
            dropped.text.contains("dropped the message"),
            "{}",
            dropped.text
        );
        assert!(!dropped.text.contains("all green"));
    }

    /// The general chat messages an unwatched project's chat only with the
    /// owner's yes to that message, by any path and in every approval mode
    /// (L112); a watched one's without asking; a person's always.
    #[test]
    fn unwatched_projects_need_the_owners_yes() {
        let _general = crate::chat::tests::general_lock();
        use crate::chat::approvals::{self, ApprovalAnswer, ApprovalRequest, Requester, decide};
        use pons_core::agent_settings::ApprovalMode;
        use serde_json::json;
        let home = crate::chat::tests::temp_home();
        let repo = canonical(&{
            let p = home.join("project");
            std::fs::create_dir_all(&p).unwrap();
            p
        });
        crate::chat::tests::register(&repo, "pr");
        let ws = ensure().unwrap();
        crate::chat::open(&ws, None).unwrap();
        let general = Some("agent:general-chat@x");
        let messages = || {
            crate::chat::status(&repo)
                .queue
                .iter()
                .map(|m| m.text.clone())
                .collect::<Vec<_>>()
        };
        let owner_allows = |repo: &str, message: &str| {
            let asked = approvals::request(
                &ws,
                &ApprovalRequest {
                    category: "tool".into(),
                    tool: SEND_TOOL.into(),
                    input: json!({ "repo": repo, "message": message }),
                    summary: "message".into(),
                    requester: "chat".into(),
                    ..Default::default()
                },
            )
            .unwrap();
            approvals::answer(
                &ws,
                &ApprovalAnswer {
                    id: asked.id,
                    allow: true,
                    ..Default::default()
                },
            )
            .unwrap();
        };
        let chat = Requester::Chat {
            lanes_dir: ws.clone(),
        };
        for mode in [ApprovalMode::Ask, ApprovalMode::Auto, ApprovalMode::Full] {
            crate::chat::set_approval_mode(&ws, Some(mode), None).unwrap();
            let settings = crate::chat::claude_settings(&ws, &ws, mode).unwrap();
            assert!(
                settings["permissions"]["ask"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(SEND_TOOL)),
                "{mode:?}: the tool asks Pons"
            );
            let decided = |repo: &str| {
                decide(
                    &ws,
                    &chat,
                    SEND_TOOL,
                    &json!({ "repo": repo, "message": "hi" }),
                    &approvals::always_allowed(&ws, None),
                )
            };
            let text = format!("unasked {mode:?}");

            // Unwatched: the tool asks the owner; anything else is refused
            // before it's sent.
            assert_eq!(decided("pr"), Decision::Ask, "{mode:?}");
            let e = send(&ws, "pr", &text, general).unwrap_err();
            assert!(e.contains("isn't watched"), "{mode:?}: {e}");
            let e = send(&ws, "pr", &text, None).unwrap_err();
            assert!(e.contains("isn't watched"), "{mode:?}: {e}");
            assert!(!messages().iter().any(|m| m.contains(&text)), "{mode:?}");
            // Yes to another message, or another project, isn't yes to this.
            owner_allows("pr", "something else");
            owner_allows("@machine:nOther:/p", &text);
            assert!(send(&ws, "pr", &text, general).is_err(), "{mode:?}");
            // Yes to this one: it goes, once.
            let asked = format!("asked {mode:?}");
            owner_allows(&repo.to_string_lossy(), &asked);
            let sent = send(&ws, "pr", &asked, general).unwrap();
            assert!(!sent.watched);
            let e = send(&ws, "pr", &asked, general).unwrap_err();
            assert!(e.contains("isn't watched"), "used up: {e}");
            // A person's message isn't the general chat's.
            send(&ws, "pr", &text, Some("human:me")).unwrap();

            // Watched: no asking, on every path.
            let w = watch(&ws, &["pr".into()], "x", Some("human:me")).unwrap();
            assert_eq!(decided("pr"), Decision::Allow, "{mode:?}");
            let watched = format!("watched {mode:?}");
            assert!(send(&ws, "pr", &watched, general).unwrap().watched);
            unwatch(&ws, Some(w.id), &[], false).unwrap();
            assert!(send(&ws, "pr", &watched, general).is_err(), "{mode:?}");
            crate::chat::update(&repo, |c| {
                c.state.queue.clear();
                Ok(())
            })
            .unwrap();
        }

        // A yes from an earlier session doesn't carry over.
        owner_allows("pr", "stale");
        super::super::reset(&ws).unwrap();
        assert!(send(&ws, "pr", "stale", general).is_err());

        // A reply the session that sent it doesn't wait for any more.
        let before = session(&ws).unwrap();
        let sent = super::super::send(
            &repo,
            &ChatSendOptions {
                text: "late".into(),
                from: Some("human:me".into()),
                ..Default::default()
            },
        )
        .unwrap();
        super::super::reset(&ws).unwrap();
        assert_eq!(session(&ws).unwrap(), before + 1);
        record_sent(&ws, registered("pr").unwrap(), sent.clone(), before).unwrap();
        assert!(read_state(&chat_dir(&ws), &ws).awaiting.is_empty());
        record_sent(&ws, registered("pr").unwrap(), sent, before + 1).unwrap();
        assert!(!read_state(&chat_dir(&ws), &ws).awaiting.is_empty());
    }

    /// Every message to a project's chat is checked where it's queued
    /// (`chat::send`), so an ordinary `chat_send` from the general chat gets
    /// the same check as `general_send`: refused before anything is queued
    /// unless a watch includes the project or the owner allowed that message
    /// (once). A request can't say it was relayed; a person's message, a Pons
    /// event and a relayed one aren't checked.
    #[test]
    fn ordinary_sends_from_the_general_chat_are_checked_before_queueing() {
        let _general = crate::chat::tests::general_lock();
        use crate::chat::approvals::{self, ApprovalAnswer, ApprovalRequest};
        use crate::{Request, execute_chat};
        use serde_json::json;
        let home = crate::chat::tests::temp_home();
        let repo = canonical(&{
            let p = home.join("plain-project");
            std::fs::create_dir_all(&p).unwrap();
            p
        });
        crate::chat::tests::register(&repo, "plain");
        let ws = ensure().unwrap();
        crate::chat::open(&ws, None).unwrap();
        let queued = |text: &str| {
            crate::chat::status(&repo)
                .queue
                .iter()
                .any(|m| m.text.contains(text))
        };
        let no_runner = |_: &Path| Ok(());
        let chat_send = |from: &str, text: &str| {
            let request: Request = serde_json::from_value(json!({
                "method": "chat_send",
                "params": { "text": text, "from": from },
            }))
            .unwrap();
            execute_chat(&repo, request, &no_runner)
        };
        let owner_allows = |message: &str| {
            let asked = approvals::request(
                &ws,
                &ApprovalRequest {
                    category: "tool".into(),
                    tool: SEND_TOOL.into(),
                    input: json!({ "repo": "plain", "message": message }),
                    summary: "message".into(),
                    requester: "chat".into(),
                    ..Default::default()
                },
            )
            .unwrap();
            approvals::answer(
                &ws,
                &ApprovalAnswer {
                    id: asked.id,
                    allow: true,
                    ..Default::default()
                },
            )
            .unwrap();
        };

        // Unwatched: refused, nothing queued, whatever its model.
        for from in ["agent:general-chat", "agent:general-chat@opus"] {
            let e = chat_send(from, "ordinary hi").unwrap_err();
            assert!(e.contains("isn't watched"), "{from}: {e}");
            let e = crate::chat::send(
                &repo,
                &ChatSendOptions {
                    text: format!("{FROM_GENERAL}prefixed hi"),
                    from: Some(from.into()),
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(e.contains("isn't watched"), "{from}: {e}");
        }
        assert!(!queued("ordinary hi") && !queued("prefixed hi"));
        // A request can't say the machine General lives on relayed it.
        let request: Request = serde_json::from_value(json!({
            "method": "chat_send",
            "params": { "text": "says relayed", "from": "agent:general-chat", "general_relay": true },
        }))
        .unwrap();
        assert!(matches!(
            request,
            Request::ChatSend {
                general_relay: false,
                ..
            }
        ));
        assert!(execute_chat(&repo, request, &no_runner).is_err());
        assert!(!queued("says relayed"));

        // The owner's yes to this message: it goes once, by either path.
        owner_allows("allowed hi");
        chat_send("agent:general-chat@x", "allowed hi").unwrap();
        assert!(queued("allowed hi"));
        assert!(chat_send("agent:general-chat@x", "allowed hi").is_err());
        owner_allows("allowed again");
        crate::chat::send(
            &repo,
            &ChatSendOptions {
                text: format!("{FROM_GENERAL}allowed again"),
                from: Some("agent:general-chat".into()),
                ..Default::default()
            },
        )
        .unwrap();
        // Refused for another reason (an attachment that isn't there): the
        // yes isn't used up.
        owner_allows("given back");
        let e = crate::chat::send(
            &repo,
            &ChatSendOptions {
                text: "given back".into(),
                from: Some("agent:general-chat".into()),
                attachments: vec![crate::chat::AttachmentInput {
                    path: Some(home.join("missing.png").to_string_lossy().into_owned()),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(!e.contains("isn't watched"), "{e}");
        chat_send("agent:general-chat", "given back").unwrap();
        // Checked, then not queued after all: the yes is given back.
        owner_allows("returned");
        let options = ChatSendOptions {
            text: "returned".into(),
            ..Default::default()
        };
        let checked = check_message(&repo, "agent:general-chat", &options).unwrap();
        assert!(chat_send("agent:general-chat", "returned").is_err(), "used");
        give_back(checked);
        chat_send("agent:general-chat", "returned").unwrap();

        // Not checked: a person, a Pons event, a relayed message, another
        // agent (not the general chat), the general chat's own chat.
        chat_send("human:me", "from a person").unwrap();
        crate::chat::send(
            &repo,
            &ChatSendOptions {
                text: "an event".into(),
                from: Some("agent:general-chat".into()),
                event: Some("checks_failed".into()),
                ..Default::default()
            },
        )
        .unwrap();
        crate::chat::send(
            &repo,
            &ChatSendOptions {
                text: format!("{FROM_GENERAL}relayed"),
                from: Some("agent:general-chat".into()),
                general_relay: true,
                ..Default::default()
            },
        )
        .unwrap();
        chat_send("agent:claude@opus", "a lane agent").unwrap();
        crate::chat::send(
            &ws,
            &ChatSendOptions {
                text: "to itself".into(),
                from: Some("agent:general-chat".into()),
                ..Default::default()
            },
        )
        .unwrap();

        // Watched: it goes without asking; unwatched again, it doesn't.
        let w = watch(&ws, &["plain".into()], "x", Some("human:me")).unwrap();
        chat_send("agent:general-chat", "while watched").unwrap();
        unwatch(&ws, Some(w.id), &[], false).unwrap();
        assert!(chat_send("agent:general-chat", "after").is_err());
        assert!(!queued("after"));
        crate::chat::update(&ws, |c| {
            c.state.queue.clear();
            Ok(())
        })
        .unwrap();
    }
}
