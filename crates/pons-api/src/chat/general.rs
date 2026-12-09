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

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use pons_core::notify::{Notification, NotifyKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::approvals::Decision;
use super::{
    ChatBriefing, ChatEntryKind, ChatSendOptions, ChatSent, ChatStatus, agents, ago_secs, chat_dir,
    latest_summary, now_ms, read_state, update,
};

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
    pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_owned())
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
    if path.as_os_str() == GENERAL_ID {
        return ensure().ok();
    }
    if !canonical(path).starts_with(canonical(&dir())) || pons_engine::find_root(path).is_ok() {
        return None;
    }
    ensure().ok()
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
    /// The repo root.
    pub path: String,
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
        })
        .ok_or_else(unknown)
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
        let repo = registered(r)?;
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
        .map(|r| r.name.as_str())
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
        .map(|r| registered(r).map(|w| w.path))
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
            .map(|r| r.name.clone())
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

/// Whether any watch includes the repo `name_or_path` names.
pub fn is_watched(name_or_path: &str) -> bool {
    let Ok(repo) = registered(name_or_path) else {
        return false;
    };
    watches()
        .iter()
        .any(|w| w.repos.iter().any(|r| r.path == repo.path))
}

/// The watches that include the repo at `root`.
fn watching(state: &super::ChatState, root: &str) -> Vec<Watch> {
    let root = canonical(Path::new(root)).to_string_lossy().into_owned();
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
    let target = registered(repo)?;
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
    let sent = super::send(
        Path::new(&target.path),
        &ChatSendOptions {
            text: format!("[From the general chat] {}", text.trim()),
            from: Some(from),
            ..Default::default()
        },
    )?;
    let id = sent.id;
    let path = target.path.clone();
    let (watched, _) = update(root, |chat| {
        chat.state.awaiting.insert(path.clone(), id);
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
}

/// `pons general status`: every registered repo's chat and agents, and the
/// watches.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Overview {
    pub repos: Vec<RepoOverview>,
    pub watches: Vec<Watch>,
}

pub fn overview(root: &Path) -> Result<Overview, String> {
    require_general(root)?;
    let state = read_state(&chat_dir(root), root);
    let running = agents::running_runs();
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
                path: key,
            }
        })
        .collect();
    Ok(Overview {
        repos,
        watches: state.watches,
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
        ("chat", Some("entry")) if event["entry"]["kind"] == "turn_end" => {
            let key = canonical(Path::new(repo)).to_string_lossy().into_owned();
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
                }
                Ok(())
            });
            let answer = result
                .as_deref()
                .map(|r| agents::clip(r.trim(), 1500))
                .unwrap_or_else(|| match error.as_deref() {
                    Some(e) if !e.is_empty() => format!("(the turn failed: {e})"),
                    _ => "(no answer text; read it with pons_chat_log)".to_owned(),
                });
            Some(WatchEvent {
                session: state.session_number(),
                repo: key,
                kind: "chat_reply".into(),
                text: format!("its main chat answered your message {id}: {answer}"),
            })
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

/// Hand a batch of watch events to the general chat as one `event` message
/// (with the watches' instructions). Events for repos no longer watched are
/// dropped, except answers to its own messages. The caller starts a runner.
pub fn deliver(events: &[WatchEvent]) -> Result<Option<(PathBuf, ChatSent)>, String> {
    let Some((root, state)) = state() else {
        return Ok(None);
    };
    let events: Vec<&WatchEvent> = events
        .iter()
        .filter(|e| e.session == state.session_number())
        .filter(|e| e.kind == "chat_reply" || !watching(&state, &e.repo).is_empty())
        .collect();
    if events.is_empty() || super::events::chain_paused(&root)? {
        return Ok(None);
    }
    let name = |repo: &str| {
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
            events.iter().any(|e| {
                w.repos
                    .iter()
                    .any(|r| canonical(Path::new(&e.repo)).to_string_lossy() == r.path)
            })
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
        use crate::chat::approvals::{Requester, decide};
        use serde_json::json;
        let home = crate::chat::tests::temp_home();
        let repo = home.join("watched-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo = canonical(&repo);
        pons_core::registry::add(&repo, Some("wr")).unwrap();
        let ws = ensure().unwrap();
        crate::chat::open(&ws, None).unwrap();
        let path = repo.to_string_lossy().into_owned();
        let landed = Notification {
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

        let w = watch(&ws, &["wr".into()], "land green lanes", Some("human:me")).unwrap();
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
        let sent = send(&ws, "wr", "one last question", None).unwrap();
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
        let sent = send(&ws, "wr", "cancel me", None).unwrap();
        super::super::unsend(&repo, sent.sent.id, None).unwrap();
        let dropped = daemon_event(&end).expect("report the dropped message");
        assert!(
            dropped.text.contains("dropped the message"),
            "{}",
            dropped.text
        );
        assert!(!dropped.text.contains("all green"));
    }
}
