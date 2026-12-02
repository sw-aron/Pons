//! `pons`: the command-line client.
//!
//! Repo commands go through `pons_api::dispatch`: to `ponsd` when it's
//! running, otherwise in-process. `pons mcp` serves the same operations to
//! agents over MCP, and `pons daemon` manages `ponsd` as a background service.

mod mcp;
mod service;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use pons_api::{Request, dispatch};
use pons_core::{Actor, Landing};
use pons_engine::{LandOutcome, LaneView, PonsRepo, SnapshotOutcome, SyncOutcome};
use serde::Serialize;
use serde::de::DeserializeOwned;

#[derive(Parser)]
#[command(name = "pons", version, about = "Agent-native source control")]
struct Cli {
    /// Print machine-readable JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    /// Run as if started in this directory.
    #[arg(short = 'C', long, global = true, value_name = "DIR")]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start managing a repo with Pons (runs `git init` if needed).
    Init {
        /// Directory to initialize (default: current directory).
        path: Option<PathBuf>,
        /// Where lane working copies go (default: ~/.pons/lanes/<repo id>).
        #[arg(long, value_name = "DIR")]
        lanes_dir: Option<PathBuf>,
    },
    /// Work with lanes: isolated workspaces, one change at a time.
    #[command(subcommand)]
    Lane(LaneCommand),
    /// List lanes (same as `pons lane list`).
    Lanes,
    /// Show what's changed in a lane (default: the lane you're in).
    Status { lane: Option<String> },
    /// Record what's on disk now (default: the lane you're in, else the main checkout).
    Snapshot { lane: Option<String> },
    /// Move a lane, or the main checkout, onto the latest trunk (default: where you are).
    Sync {
        lane: Option<String>,
        /// Sync the main checkout even when run from inside a lane.
        #[arg(long, conflicts_with = "lane")]
        main: bool,
    },
    /// Put a lane's change on trunk (default: the lane you're in).
    Land { lane: Option<String> },
    /// Show recent landings with their provenance.
    Log {
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
    /// Serve Pons to agents over MCP on stdin/stdout.
    Mcp,
    /// Manage ponsd, the background daemon.
    #[command(subcommand)]
    Daemon(DaemonCommand),
}

#[derive(Subcommand)]
enum LaneCommand {
    /// Create a lane starting from trunk.
    New {
        name: String,
        /// What this change is for. Becomes the commit message.
        #[arg(short, long)]
        intent: String,
        /// Who is working here, as kind:name[@model], e.g. agent:claude@claude-opus-5-5.
        /// Defaults to $PONS_ACTOR, else human:$USER.
        #[arg(long, env = "PONS_ACTOR")]
        actor: Option<String>,
        /// Link or id of the conversation driving this lane, e.g. a T3 Code thread.
        #[arg(long, env = "PONS_THREAD")]
        thread: Option<String>,
    },
    /// List lanes.
    List,
    /// Show one lane (default: the lane you're in).
    Show { name: Option<String> },
    /// Set the intent of a lane's current change.
    Describe {
        name: String,
        #[arg(short, long)]
        intent: String,
    },
    /// Remove a lane and delete its working copy.
    Rm { name: String },
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Install and start ponsd as a background service (launchd or systemd).
    Install,
    /// Stop ponsd and remove the background service.
    Uninstall,
    /// Show whether ponsd is running and which repos it serves.
    Status,
}

fn main() {
    let cli = Cli::parse();
    let json = cli.json;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("starting tokio runtime");
    if let Err(err) = runtime.block_on(run(cli)) {
        if json {
            println!("{}", serde_json::json!({ "error": format!("{err:#}") }));
        } else {
            eprintln!("error: {err:#}");
        }
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let cwd = match &cli.dir {
        Some(dir) => dir.clone(),
        None => std::env::current_dir().context("reading current directory")?,
    };
    let out = Output { json: cli.json };
    match cli.command {
        Command::Init { path, lanes_dir } => {
            let path = path.map(|p| cwd.join(p)).unwrap_or(cwd);
            let mut repo = PonsRepo::init(&path).await?;
            if let Some(dir) = lanes_dir {
                repo.set_lanes_dir(&path.join(dir))?;
            }
            out.print(
                &serde_json::json!({
                    "root": repo.root(),
                    "trunk": repo.config().trunk,
                    "authority": repo.config().authority,
                    "lanes_dir": repo.lanes_dir(),
                }),
                || {
                    format!(
                        "Initialized Pons in {}\n  trunk: {}\n  lanes: {}",
                        repo.root().display(),
                        repo.config().trunk,
                        repo.lanes_dir().display()
                    )
                },
            )
        }
        Command::Lane(LaneCommand::New {
            name,
            intent,
            actor,
            thread,
        }) => {
            let actor = match actor {
                Some(a) => a.parse::<Actor>()?.to_string(),
                None => {
                    Actor::human(std::env::var("USER").unwrap_or_else(|_| "me".into())).to_string()
                }
            };
            let view: LaneView = call(
                &cwd,
                Request::LaneNew {
                    name,
                    intent,
                    actor,
                    thread,
                },
            )
            .await?;
            out.print(&view, || {
                format!(
                    "Created lane {} at {}\n  cd {}",
                    view.lane.name, view.lane.path, view.lane.path
                )
            })
        }
        Command::Lane(LaneCommand::List) | Command::Lanes => {
            let lanes: Vec<LaneView> = call(&cwd, Request::Lanes).await?;
            out.print(&lanes, || render_lane_list(&lanes))
        }
        Command::Lane(LaneCommand::Show { name }) | Command::Status { lane: name } => {
            let lane = resolve_lane(&cwd, name)?;
            let view: LaneView = call(&cwd, Request::Status { lane }).await?;
            out.print(&view, || render_lane(&view))
        }
        Command::Lane(LaneCommand::Describe { name, intent }) => {
            let view: LaneView = call(&cwd, Request::LaneDescribe { lane: name, intent }).await?;
            out.print(&view, || {
                format!("Lane {}: {}", view.lane.name, view.lane.intent)
            })
        }
        Command::Lane(LaneCommand::Rm { name }) => {
            let _: serde_json::Value =
                call(&cwd, Request::LaneRemove { lane: name.clone() }).await?;
            out.print(&serde_json::json!({ "removed": name }), || {
                format!("Removed lane {name}")
            })
        }
        Command::Snapshot { lane } => {
            let lane = lane.or_else(|| current_lane(&cwd));
            let outcome: SnapshotOutcome =
                call(&cwd, Request::Snapshot { lane: lane.clone() }).await?;
            out.print(&outcome, || {
                let what = lane.as_deref().unwrap_or("main checkout");
                if outcome.changed {
                    format!(
                        "Recorded changes in {what} (change {})",
                        short(&outcome.change_id)
                    )
                } else {
                    format!("No new changes in {what}")
                }
            })
        }
        Command::Sync { lane, main } => {
            let lane = if main {
                None
            } else {
                lane.or_else(|| current_lane(&cwd))
            };
            let outcome: SyncOutcome = call(&cwd, Request::Sync { lane }).await?;
            out.print(&outcome, || {
                let tip = short(&outcome.trunk_commit_id);
                match (outcome.moved, outcome.has_conflict) {
                    (false, _) => {
                        format!("{} is already on the latest trunk ({tip})", outcome.target)
                    }
                    (true, false) => format!("Moved {} onto trunk {tip}", outcome.target),
                    (true, true) => format!(
                        "Moved {} onto trunk {tip}, with conflicts to resolve (see `pons status`)",
                        outcome.target
                    ),
                }
            })
        }
        Command::Land { lane } => {
            let lane = resolve_lane(&cwd, lane)?;
            let landed: LandOutcome = call(&cwd, Request::Land { lane }).await?;
            out.print(&landed, || {
                format!(
                    "Landed lane {} on {} at {}\n  change {}\n  lane continues with change {}",
                    landed.lane,
                    landed.trunk,
                    short(&landed.commit_id),
                    short(&landed.change_id),
                    short(&landed.next_change_id)
                )
            })
        }
        Command::Log { limit } => {
            let landings: Vec<Landing> = call(&cwd, Request::Log { limit }).await?;
            out.print(&landings, || render_log(&landings))
        }
        Command::Mcp => mcp::serve(cwd).await,
        Command::Daemon(DaemonCommand::Install) => {
            let message = service::install()?;
            out.print(
                &serde_json::json!({ "installed": true, "message": message }),
                || message,
            )
        }
        Command::Daemon(DaemonCommand::Uninstall) => {
            let message = service::uninstall()?;
            out.print(
                &serde_json::json!({ "installed": false, "message": message }),
                || message,
            )
        }
        Command::Daemon(DaemonCommand::Status) => {
            let status = service::status().await;
            out.print(&status, || service::render_status(&status))
        }
    }
}

/// Send a request (to ponsd, or in-process) and decode the reply.
async fn call<T: DeserializeOwned>(cwd: &Path, request: Request) -> Result<T> {
    let value = dispatch(cwd, request).await.map_err(|e| anyhow!(e))?;
    serde_json::from_value(value).context("decoding reply")
}

struct Output {
    json: bool,
}

impl Output {
    fn print<T: Serialize>(&self, value: &T, text: impl FnOnce() -> String) -> Result<()> {
        if self.json {
            println!("{}", serde_json::to_string_pretty(value)?);
        } else {
            println!("{}", text());
        }
        Ok(())
    }
}

/// The lane whose working copy contains `cwd`, if any. Read from the lane's
/// own `.jj` directory, so it needs no repo access.
fn current_lane(cwd: &Path) -> Option<String> {
    let cwd = std::fs::canonicalize(cwd).ok()?;
    for dir in cwd.ancestors() {
        let jj = dir.join(".jj");
        if jj.join(pons_core::LANE_ROOT_POINTER).is_file() {
            // A lane's directory name is its lane name.
            return dir.file_name().map(|n| n.to_string_lossy().into_owned());
        }
        if jj.is_dir() {
            return None; // the main checkout
        }
    }
    None
}

fn resolve_lane(cwd: &Path, name: Option<String>) -> Result<String> {
    if let Some(name) = name {
        return Ok(name);
    }
    match current_lane(cwd) {
        Some(name) => Ok(name),
        None => bail!("not inside a lane; pass a lane name (see `pons lanes`)"),
    }
}

fn render_lane_list(lanes: &[LaneView]) -> String {
    if lanes.is_empty() {
        return "No lanes. Create one with `pons lane new <name> --intent \"...\"`.".to_owned();
    }
    lanes
        .iter()
        .map(|v| {
            let mut flags = Vec::new();
            if v.has_conflict {
                flags.push("CONFLICT");
            }
            if !v.on_trunk_tip {
                flags.push("behind trunk");
            }
            let flags = if flags.is_empty() {
                String::new()
            } else {
                format!("  ({})", flags.join(", "))
            };
            format!(
                "{:<16} {:<9} {:>3} files  {}  {}{}",
                v.lane.name,
                v.lane.status.as_str(),
                v.files.len(),
                v.lane.provenance.actor,
                first_line(&v.lane.intent),
                flags
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_lane(v: &LaneView) -> String {
    let mut out = format!(
        "Lane {} ({})\n  intent: {}\n  actor:  {}\n",
        v.lane.name,
        v.lane.status.as_str(),
        if v.lane.intent.is_empty() {
            "(none yet)"
        } else {
            first_line(&v.lane.intent)
        },
        v.lane.provenance.actor
    );
    if let Some(thread) = &v.lane.provenance.thread {
        out.push_str(&format!("  thread: {thread}\n"));
    }
    out.push_str(&format!(
        "  change: {}\n  path:   {}\n",
        short(&v.lane.change_id),
        v.lane.path
    ));
    if v.has_conflict {
        out.push_str("  CONFLICT: resolve the files marked below, then `pons land`\n");
    }
    if !v.on_trunk_tip {
        out.push_str("  behind trunk: `pons sync` or `pons land` will rebase it\n");
    }
    if v.files.is_empty() {
        out.push_str("  no changes");
    } else {
        for f in &v.files {
            out.push_str(&format!("  {:<9} {}\n", f.kind, f.path));
        }
        out.pop();
    }
    out
}

fn render_log(landings: &[Landing]) -> String {
    if landings.is_empty() {
        return "No landings yet.".to_owned();
    }
    landings
        .iter()
        .map(|l| {
            let mut line = format!(
                "{}  {}  [{}] {}",
                short(&l.commit_id),
                l.provenance.actor,
                l.lane,
                first_line(&l.intent)
            );
            if let Some(thread) = &l.provenance.thread {
                line.push_str(&format!("\n              thread: {thread}"));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}
