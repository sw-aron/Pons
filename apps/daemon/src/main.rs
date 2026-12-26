//! `ponsd`: the always-on Pons daemon.
//!
//! - Listens on a Unix socket (`~/.pons/ponsd.sock`, or `$PONS_SOCKET`; a
//!   named pipe on Windows) and speaks the newline-delimited JSON protocol from `pons-api`.
//! - Gives each repo one owner thread, so every write to a repo goes
//!   through a single writer: no lock races between agents.
//! - Watches each repo's main checkout and lanes and snapshots them shortly
//!   after files change, so work is captured without anyone running `pons`.
//! - Optionally serves the same protocol over authenticated HTTP for remote
//!   clients (`--http`, or `listen` / `tailscale` in `~/.pons/remote.toml`);
//!   see `remote`. A listener that can't bind is retried in the background
//!   and never stops the daemon.

mod access;
mod chat_events;
mod elsewhere;
mod events;
mod exit;
mod github;
mod peers;
mod push;
mod remote;
mod repo_actor;
mod trunk;
mod watch;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use pons_api::{Envelope, Reply, Request, ping_info, socket_path, version_info};
use pons_platform::local::{Listener, Stream};
use pons_platform::signal::Shutdown;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::repo_actor::RepoHandle;

#[derive(Parser)]
#[command(name = "ponsd", version, about = "The Pons daemon")]
struct Args {
    /// Socket to listen on (default: $PONS_SOCKET or ~/.pons/ponsd.sock).
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
    /// How long files must be quiet before a lane is snapshotted.
    #[arg(long, default_value_t = 300, value_name = "MS")]
    debounce_ms: u64,
    /// Also serve authenticated HTTP on this address (e.g. 127.0.0.1:7878).
    /// Default: `listen` in ~/.pons/remote.toml, else off.
    #[arg(long, value_name = "ADDR")]
    http: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Daemon {
    repos: Arc<Mutex<HashMap<PathBuf, RepoHandle>>>,
    debounce: Duration,
    /// The HTTP listener's state, if it's on.
    remote: remote::Shared,
    /// Repos whose main chat this process is running turns for.
    chats: Arc<Mutex<HashSet<PathBuf>>>,
    shutting_down: Arc<AtomicBool>,
    /// Chats whose `!` commands this process follows (#147).
    shells: Arc<Mutex<HashSet<pons_api::chat::shell::Target>>>,
}

impl Daemon {
    /// Run the repo's queued chat turns in this process if nobody is (the
    /// chat's runner lock also keeps out other processes). Turn progress
    /// goes out as `chat` events on `/v1/events`.
    pub(crate) fn ensure_chat_runner(&self, runtime: &tokio::runtime::Handle, root: &Path) {
        if self.shutting_down.load(Ordering::Relaxed) || !pons_api::chat::needs_runner(root) {
            return;
        }
        if !self
            .chats
            .lock()
            .expect("chat registry poisoned")
            .insert(root.to_owned())
        {
            return;
        }
        let daemon = self.clone();
        let handle = runtime.clone();
        let root = root.to_owned();
        runtime.spawn_blocking(move || {
            log(&format!("chat: running turns for {}", root.display()));
            // The shared event feed has no per-conversation authorization.
            let stopping = || daemon.shutting_down.load(Ordering::Relaxed);
            let drained = if pons_api::chat::threads::workspace(&root) {
                pons_api::chat::drain_until_shutdown(&root, &stopping, &|_| {})
            } else {
                pons_api::chat::drain_until_shutdown(&root, &stopping, &events::emit)
            };
            if let Err(e) = &drained {
                log(&format!("chat: {}: {e}", root.display()));
            }
            daemon
                .chats
                .lock()
                .expect("chat registry poisoned")
                .remove(&root);
            // A message queued after the drain's last look, while this repo
            // was still marked as running, would otherwise wait.
            if drained.is_ok() {
                daemon.ensure_chat_runner(&handle, &root);
            }
        });
    }

    /// Follow a chat's running `!` commands in this process if nobody is:
    /// their output goes into the transcript and out as events.
    pub(crate) fn ensure_shell_follower(
        &self,
        runtime: &tokio::runtime::Handle,
        target: pons_api::chat::shell::Target,
    ) {
        if !pons_api::chat::shell::needs_follower(&target) {
            return;
        }
        if !self
            .shells
            .lock()
            .expect("shell registry poisoned")
            .insert(target.clone())
        {
            return;
        }
        let daemon = self.clone();
        let handle = runtime.clone();
        runtime.spawn_blocking(move || {
            let followed = pons_api::chat::shell::follow(&target, &events::emit);
            if let Err(e) = &followed {
                log(&format!("shell: {}: {e}", target.root().display()));
            }
            daemon
                .shells
                .lock()
                .expect("shell registry poisoned")
                .remove(&target);
            // A command started while this follower was finishing.
            if followed.is_ok() {
                daemon.ensure_shell_follower(&handle, target);
            }
        });
    }

    async fn chat(&self, root: PathBuf, request: Request) -> Result<serde_json::Value, String> {
        let daemon = self.clone();
        let runtime = tokio::runtime::Handle::current();
        // Approval requests and answers go out on `/v1/events` too, so the
        // app can show a card (or a notification) without waiting for its
        // transcript poll.
        let approval_event = match &request {
            Request::ChatApprovalRequest { .. } => Some("approval_request"),
            Request::ChatAnswer { .. } | Request::ChatApprovalCancel { .. } => {
                Some("approval_answer")
            }
            _ => None,
        };
        // Queueing, cancelling or dismissing an exit shows at once.
        let exit_event = matches!(request, Request::ExitQueue { .. } | Request::ExitCancel);
        // So does a decision (L116) recorded, answered or closed.
        // So does a secret request (L120) asked, answered or deleted in the
        // main chat or General: its status carries the cards (names and
        // reasons only). So does a connector sign-in request (L143).
        let decision_event = matches!(
            request,
            Request::ChatDecisionAdd { .. }
                | Request::ChatDecisionWithdraw { .. }
                | Request::ChatDecisionMark { .. }
                | Request::ChatDecisionAnswer { .. }
                | Request::ChatDecisionDismiss { .. }
                | Request::ChatSecretFill { .. }
                | Request::ChatSecretDecline { .. }
                | Request::ChatSecretDelete { .. }
                | Request::ChatConnectorDecline { .. }
        ) || matches!(
            &request,
            Request::ChatSecretAsk { lane: None, .. }
                | Request::ChatConnectorAsk { lane: None, .. }
        );
        // And anything else that changes the open decisions: taking back an
        // answer (unsend, a cleared queue) opens its decision again. The
        // phone follows a chat by these events (decision-sync).
        let decisions_before =
            (!decision_event && request.is_write()).then(|| pons_api::chat::decisions::rev(&root));
        let repo = root.clone();
        // The chat whose `!` commands this request may start or move.
        let shell_target = pons_api::chat::shell::Target::new(
            &root,
            match &request {
                Request::ChatRun { lane, .. }
                | Request::ChatRunStop { lane, .. }
                | Request::ChatRunOutput { lane, .. } => lane.as_deref(),
                _ => None,
            },
        );
        let started_shell = matches!(request, Request::ChatRun { .. });
        let result = tokio::task::spawn_blocking(move || {
            pons_api::execute_chat(&root, request, &|root| {
                daemon.ensure_chat_runner(&runtime, root);
                Ok(())
            })
        })
        .await
        .map_err(|e| e.to_string())?;
        if let (Some(event), Ok(approval)) = (approval_event, &result)
            && !approval.is_null()
        {
            events::emit(serde_json::json!({
                "type": "chat",
                "event": event,
                "repo": repo.to_string_lossy(),
                "approval": approval,
            }));
        }
        let decisions_changed =
            decisions_before.is_some_and(|before| before != pons_api::chat::decisions::rev(&repo));
        if (decision_event || decisions_changed) && result.is_ok() {
            events::emit(serde_json::json!({
                "type": "chat",
                "event": "status",
                "repo": repo.to_string_lossy(),
                "status": pons_api::chat::status(&repo),
            }));
        }
        if exit_event && result.is_ok() {
            events::emit(pons_api::exit::event(
                &repo,
                pons_api::exit::status(&repo).as_ref(),
            ));
        }
        if started_shell
            && let Ok(value) = &result
            && let Ok(command) =
                serde_json::from_value::<pons_api::chat::shell::ShellCommand>(value.clone())
        {
            shell_target.emit(
                &[pons_api::chat::shell::start_entry(&command)],
                &events::emit,
            );
        }
        self.ensure_shell_follower(&tokio::runtime::Handle::current(), shell_target);
        result
    }
}

fn main() -> Result<()> {
    if pons_api::chat::live::preview::daemon_entry()? {
        return Ok(());
    }
    let args = Args::parse();
    let socket = args.socket.clone().unwrap_or_else(socket_path);
    // Helpers that run in this process (remote ops like `test`) send their
    // repo requests through `pons_api::dispatch`; point it back at this
    // daemon so each repo keeps a single writer. Set before any threads start.
    unsafe {
        std::env::set_var("PONS_SOCKET", &socket);
        std::env::set_var("PONS_DAEMON", "require");
        // The background service says where Pons's folder is. What ponsd
        // starts needn't be told, if it's the usual one: a test with a home
        // folder of its own means the one in there.
        let usual = pons_platform::home_dir().map(|home| home.join(".pons"));
        if usual
            .is_some_and(|dir| std::env::var_os("PONS_HOME").as_deref() == Some(dir.as_os_str()))
        {
            std::env::remove_var("PONS_HOME");
        }
        // launchd's PATH is short: find agents where their installers put
        // them, also ones installed while ponsd runs (L118).
        pons_api::extend_process_path();
    }
    pons_platform::with_main_stack(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("starting tokio runtime")?
            .block_on(serve(args, socket))
    })
}

async fn serve(args: Args, socket: PathBuf) -> Result<()> {
    let mut listener = Listener::bind(&socket).await?;
    log(&format!("listening on {}", socket.display()));

    let daemon = Daemon {
        repos: Arc::new(Mutex::new(HashMap::new())),
        debounce: Duration::from_millis(args.debounce_ms),
        remote: Arc::new(Mutex::new(None)),
        chats: Arc::new(Mutex::new(HashSet::new())),
        shutting_down: Arc::new(AtomicBool::new(false)),
        shells: Arc::new(Mutex::new(HashSet::new())),
    };

    // Chats with queued messages or a turn whose runner went away (the
    // daemon restarted mid-turn) carry on.
    let runtime = tokio::runtime::Handle::current();
    // A connector sign-in that ends (L143) tells the apps, and wakes the
    // chat whose card it answered.
    {
        let daemon = daemon.clone();
        let runtime = runtime.clone();
        pons_api::connectors::set_hooks(pons_api::connectors::Hooks {
            emit: events::emit,
            wake: Box::new(move |root| daemon.ensure_chat_runner(&runtime, root)),
        });
    }
    for repo in pons_api::registered_repos().unwrap_or_default() {
        daemon.ensure_chat_runner(&runtime, Path::new(&repo.path));
    }
    match pons_api::chat::threads::recover() {
        Ok(roots) => {
            for root in roots {
                daemon.ensure_chat_runner(&runtime, &root);
            }
        }
        Err(e) => log(&format!("thread recovery: {e}")),
    }
    let general = pons_api::chat::general::dir();
    if general.is_dir()
        && let Some(root) = pons_api::chat::general::resolve(&general)
    {
        daemon.ensure_chat_runner(&runtime, &root);
    }
    // `!` commands left running by an earlier daemon (one that crashed) are
    // followed again; ones that ended meanwhile get their end recorded.
    for target in pons_api::chat::shell::unfinished() {
        daemon.ensure_shell_follower(&runtime, target);
    }

    let config = match pons_core::remote::read_config() {
        Ok(config) => config,
        Err(e) => {
            log(&format!("remote: ignoring unreadable config: {e}"));
            Default::default()
        }
    };
    let target = match (args.http.clone(), config.tailscale, config.listen.clone()) {
        (Some(listen), _, _) => Some(remote::Target::Addr(listen)),
        (None, true, _) => Some(remote::Target::Tailscale {
            port: config.tailscale_port(),
        }),
        (None, false, Some(listen)) => Some(remote::Target::Addr(listen)),
        (None, false, None) => None,
    };
    if target.is_none() {
        tokio::spawn(turn_on_remote_access(daemon.clone()));
    }
    if let Some(target) = target {
        // Binds in the background and retries; never stops the daemon.
        remote::start(
            daemon.clone(),
            target,
            config.cf_access,
            daemon.remote.clone(),
        );
    }

    let notify_every = std::env::var("PONS_NOTIFY_INTERVAL_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(10));
    push::start();
    tokio::spawn(events::watch_notifications(notify_every, daemon.clone()));
    tokio::spawn(events::watch_agent_notifications(
        notify_every,
        daemon.clone(),
    ));
    tokio::spawn(events::watch_progress(daemon.clone()));
    tokio::spawn(exit::watch(daemon.clone()));
    tokio::spawn(poll_devices());
    tokio::spawn(sweep_finished_lanes());
    tokio::spawn(guard_disk());
    tokio::spawn(peers::find());
    tokio::spawn(elsewhere::follow());
    tokio::spawn(github::poll());
    tokio::spawn(trunk::watch());
    tokio::spawn(sweep_secret_requests());

    let mut shutdown = Shutdown::new().context("installing the shutdown handler")?;
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok(stream) => {
                        let daemon = daemon.clone();
                        tokio::spawn(async move {
                            if let Err(e) = serve_connection(daemon, stream).await {
                                log(&format!("connection error: {e:#}"));
                            }
                        });
                    }
                    Err(e) => log(&format!("accept failed: {e}")),
                }
            }
            _ = shutdown.recv() => break,
        }
    }
    daemon.shutting_down.store(true, Ordering::Relaxed);
    log("shutting down");
    listener.close();
    // `!` commands don't outlive the daemon that ran them (#147).
    let _ = tokio::task::spawn_blocking(|| pons_api::chat::shell::stop_all(&events::emit)).await;
    Ok(())
}

/// Remote access is on over Tailscale unless the owner says otherwise (L117):
/// when Tailscale is running and they never set it up, turn it on. Ends as
/// soon as they choose, Off included.
async fn turn_on_remote_access(daemon: Daemon) {
    while !pons_core::remote::is_configured() {
        let on = tokio::task::spawn_blocking(|| {
            // A tagged machine isn't a person's, so it isn't one of theirs.
            pons_core::tailscale::tailnet()?.owner()?;
            pons_core::remote::configure_tailscale_by_default().map_err(|e| e.to_string())
        })
        .await;
        if let Ok(Ok(true)) = on {
            log(
                "remote: on over Tailscale, for your own machines and phones (pons daemon serve-remote --off turns it off)",
            );
            let target = remote::Target::Tailscale {
                port: pons_core::tailscale::DEFAULT_PORT,
            };
            remote::start(daemon.clone(), target, None, daemon.remote.clone());
            return;
        }
        tokio::time::sleep(peers::poll_interval()).await;
    }
}

/// Delete secrets saved from chats' request cards (L120) once they expire,
/// and retry failed deletes, every minute. Only reads a small file when
/// nothing is due.
async fn sweep_secret_requests() {
    let mut tick = tokio::time::interval(Duration::from_secs(60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Ok(Err(e)) = tokio::task::spawn_blocking(pons_api::chat::secrets::sweep).await {
            log(&format!("secret requests: {e}"));
        }
    }
}

/// Delete build output from finished lanes every 5 minutes (or
/// `$PONS_LANE_CLEAN_INTERVAL_MS`), off the repo threads. Landing queues it
/// already; this catches
/// lanes that were busy then (an agent that lands its own lane is still
/// running when it lands) and leftover trash. Each repo's lanes are only
/// walked again once they've moved on.
async fn sweep_finished_lanes() {
    let every = std::env::var("PONS_LANE_CLEAN_INTERVAL_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(5 * 60));
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Not right at startup: the daemon has enough to do then.
    tick.tick().await;
    loop {
        tick.tick().await;
        let repos = pons_api::registered_repos().unwrap_or_default();
        for entry in repos {
            let root = std::path::PathBuf::from(&entry.path);
            if !root.join(".pons").is_dir() {
                continue;
            }
            match pons_api::lane_clean::sweep(&root).await {
                Ok(report) => {
                    for lane in report.lanes.iter().filter(|l| l.status == "cleaned") {
                        log(&format!(
                            "lane clean: {}: deleted {} of {}'s build output",
                            root.display(),
                            pons_api::lane_clean::human_bytes(lane.bytes),
                            lane.lane
                        ));
                    }
                    for (lane, left) in report
                        .lanes
                        .iter()
                        .flat_map(|l| l.left.iter().map(move |left| (&l.lane, left)))
                    {
                        log(&format!(
                            "lane clean: {}: kept {lane}/{}: {}",
                            root.display(),
                            left.path,
                            left.reason
                        ));
                    }
                }
                Err(e) => log(&format!("lane clean: {}: {e}", root.display())),
            }
        }
    }
}

/// The disk guard (lane storage, stage 2): check free space on the volumes
/// holding lanes and main checkouts every 5 minutes (or
/// `$PONS_DISK_GUARD_INTERVAL_MS`), off the repo threads. Below the warning
/// line it tells the owner; below the action line it cleans finished lanes'
/// build output, oldest first (see `pons_api::disk_guard`). Agent starts
/// and new lanes check on their own too.
async fn guard_disk() {
    let every = std::env::var("PONS_DISK_GUARD_INTERVAL_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(5 * 60));
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick is right away: a disk that filled while ponsd was
    // down is noticed at once.
    loop {
        tick.tick().await;
        match pons_api::disk_guard::check().await {
            Ok(report) => {
                for c in &report.cleanups {
                    log(&format!("disk guard: volume {}: {}", c.volume, c.message));
                }
                for e in &report.errors {
                    log(&format!("disk guard: {e}"));
                }
            }
            Err(e) => log(&format!("disk guard: {e}")),
        }
    }
}

/// Poll the paired devices' health (#134) every 30 seconds (or
/// `$PONS_DEVICE_POLL_MS`), so lists and routing know who's online without
/// waiting on a probe. Nothing happens with no devices.
async fn poll_devices() {
    let every = std::env::var("PONS_DEVICE_POLL_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(30));
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut was_online: HashMap<String, bool> = HashMap::new();
    loop {
        tick.tick().await;
        if pons_core::devices::devices().map_or(true, |d| d.is_empty()) {
            continue;
        }
        let Ok(Ok(state)) = tokio::task::spawn_blocking(pons_api::devices::poll_all).await else {
            continue;
        };
        let names: HashMap<String, String> = pons_core::devices::devices()
            .unwrap_or_default()
            .into_iter()
            .map(|d| (d.id, d.name))
            .collect();
        for (id, s) in state {
            if was_online.insert(id.clone(), s.online) != Some(s.online) {
                let name = names.get(&id).cloned().unwrap_or(id);
                log(&format!(
                    "devices: {name} is {}",
                    if s.online { "online" } else { "offline" }
                ));
                events::emit(serde_json::json!({
                    "type": "device",
                    "device": name,
                    "online": s.online,
                }));
            }
        }
    }
}

async fn serve_connection(daemon: Daemon, stream: Stream) -> Result<()> {
    // Which process is on the other end, as the OS says (L138): recorded
    // with the requests that say which client sent them.
    let peer = pons_platform::local::peer_pid(&stream);
    let (read, mut write) = pons_platform::local::split(stream);
    let mut lines = BufReader::new(read).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Envelope>(&line) {
            Ok(mut envelope) => {
                let id = envelope.id;
                envelope.request.arrived_locally(peer);
                // MCP connections' servers (L127): ponsd calls them, with
                // their tokens, for runs on this machine; only from here.
                // General reaching another machine (L117): the same.
                let result = if let Request::ChatThreads { operation } = envelope.request {
                    let owner = daemon.clone();
                    let runtime = tokio::runtime::Handle::current();
                    tokio::task::spawn_blocking(move || {
                        pons_api::chat::threads::dispatch(
                            operation,
                            Some(&|root| owner.ensure_chat_runner(&runtime, root)),
                            None,
                            &|_| true,
                        )
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r)
                } else if pons_api::chat::threads::workspace(&envelope.repo) {
                    // Only the local enforced approval waiter. No project
                    // lookup, remote route or general chat event broadcast.
                    tokio::task::spawn_blocking(move || {
                        pons_api::chat::threads::worker_approval(&envelope.repo, envelope.request)
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r)
                } else if envelope.request.is_mcp_connection() {
                    mcp_connection(envelope).await
                } else if envelope.request.is_connector() {
                    connector(envelope).await
                } else {
                    match elsewhere::intercept(&daemon, &envelope).await {
                        Some(result) => result,
                        None => handle(&daemon, envelope).await,
                    }
                };
                match result {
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
                }
            }
            Err(e) => Reply {
                id: 0,
                result: None,
                error: Some(format!("bad request: {e}")),
            },
        };
        let mut out = serde_json::to_string(&reply)?;
        out.push('\n');
        write.write_all(out.as_bytes()).await?;
    }
    Ok(())
}

/// An MCP connection request from a run's `pons` server (L127), off the
/// async threads: it waits on the connection's server.
async fn mcp_connection(envelope: Envelope) -> Result<serde_json::Value, String> {
    pons_core::peers::refuse_remote_repo(&envelope.repo)?;
    let Envelope { repo, request, .. } = envelope;
    tokio::task::spawn_blocking(move || pons_api::mcp_connections::serve(&repo, request))
        .await
        .map_err(|e| format!("the MCP connection call failed: {e}"))?
}

/// A connector request (L143), off the async threads: it runs the owner's
/// `claude` and `codex` (a sign-in carries on in a thread of its own).
async fn connector(envelope: Envelope) -> Result<serde_json::Value, String> {
    let Envelope { request, .. } = envelope;
    let write = request.is_write();
    let method = serde_json::to_value(&request)
        .ok()
        .and_then(|v| v["method"].as_str().map(str::to_owned));
    let result = tokio::task::spawn_blocking(move || pons_api::connectors::serve(request, true))
        .await
        .map_err(|e| format!("the connector request failed: {e}"))?;
    if write {
        // Which request, and whether it worked: never what a CLI printed.
        events::emit(serde_json::json!({
            "type": "connector",
            "event": "request",
            "method": method,
            "ok": result.is_ok(),
        }));
    }
    result
}

pub(crate) async fn handle(
    daemon: &Daemon,
    envelope: Envelope,
) -> Result<serde_json::Value, String> {
    pons_core::peers::refuse_remote_repo(&envelope.repo)?;
    if envelope.request.is_daemon_info() {
        let mut info = if envelope.request == Request::Version {
            version_info()
        } else {
            ping_info()
        };
        let repos: Vec<String> = daemon
            .repos
            .lock()
            .expect("repo registry poisoned")
            .keys()
            .map(|p| p.display().to_string())
            .collect();
        info["repos"] = serde_json::json!(repos);
        let remote = daemon.remote.lock().expect("remote state poisoned").clone();
        // `http`: the bound address while listening (kept for older clients).
        let http = remote
            .as_ref()
            .filter(|r| r.state == "listening")
            .and_then(|r| r.addrs.first().cloned());
        info["http"] = serde_json::json!(http);
        info["remote"] = serde_json::json!(remote);
        return Ok(info);
    }
    // The general chat (L112) isn't a repo: its workspace is its root.
    if let Some(root) = pons_api::general_chat_root(&envelope.repo, &envelope.request)? {
        return daemon.chat(root, envelope.request).await;
    }
    let root = pons_engine::find_root(&envelope.repo).map_err(|e| e.to_string())?;
    if envelope.request.is_chat() {
        return daemon.chat(root, envelope.request).await;
    }
    // Walking and deleting build output can take a while: never on the
    // repo's thread, where every other request for the repo would wait.
    if matches!(envelope.request, Request::LaneClean { .. }) {
        let write = envelope.request.is_write();
        let result = pons_api::lane_clean::serve(&root, envelope.request).await;
        if write {
            events::emit(serde_json::json!({
                "type": "request",
                "repo": root,
                "method": "lane_clean",
                "ok": result.is_ok(),
            }));
        }
        return result;
    }
    // Sizes are measured on a thread of their own; a request that waits
    // for one mustn't hold up the repo's thread either.
    if matches!(envelope.request, Request::Storage { .. }) {
        return pons_api::storage::serve(&root, envelope.request).await;
    }
    // Measuring lanes walks every file in them: not on the repo's thread
    // either.
    if matches!(envelope.request, Request::LaneCost { .. }) {
        return pons_api::lane_cost::serve(&root, envelope.request).await;
    }
    let handle = {
        let mut repos = daemon.repos.lock().expect("repo registry poisoned");
        match repos.get(&root) {
            Some(handle) if handle.is_alive() => handle.clone(),
            _ => {
                let handle = RepoHandle::start(root.clone(), daemon.debounce)?;
                log(&format!("serving {}", root.display()));
                repos.insert(root, handle.clone());
                handle
            }
        }
    };
    handle.call(envelope.request).await
}

pub(crate) fn log(message: &str) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    eprintln!("[ponsd {secs}] {message}");
}
