//! `pons`: the command-line client.
//!
//! In v1 the CLI drives the engine in-process. Once `ponsd` exists, the same
//! commands become thin calls to the daemon's API.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use pons_core::{Actor, Provenance};
use pons_engine::{LaneView, PonsRepo};
use serde::Serialize;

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
    /// Record what's on disk in a lane right now (default: the lane you're in).
    Snapshot { lane: Option<String> },
    /// Put a lane's change on trunk (default: the lane you're in).
    Land { lane: Option<String> },
    /// Show recent landings with their provenance.
    Log {
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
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

fn main() {
    let cli = Cli::parse();
    let json = cli.json;
    let runtime = tokio::runtime::Runtime::new().expect("starting tokio runtime");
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
            let repo = PonsRepo::open(&cwd)?;
            let actor = match actor {
                Some(a) => a.parse::<Actor>()?,
                None => Actor::human(std::env::var("USER").unwrap_or_else(|_| "me".into())),
            };
            let view = repo
                .lane_new(&name, &intent, Provenance { actor, thread })
                .await?;
            out.print(&view, || {
                format!(
                    "Created lane {} at {}\n  cd {}",
                    view.lane.name, view.lane.path, view.lane.path
                )
            })
        }
        Command::Lane(LaneCommand::List) | Command::Lanes => {
            let repo = PonsRepo::open(&cwd)?;
            let lanes = repo.lanes().await?;
            out.print(&lanes, || render_lane_list(&lanes))
        }
        Command::Lane(LaneCommand::Show { name }) | Command::Status { lane: name } => {
            let repo = PonsRepo::open(&cwd)?;
            let name = resolve_lane(&repo, name, &cwd).await?;
            let view = repo.lane(&name).await?;
            out.print(&view, || render_lane(&view))
        }
        Command::Lane(LaneCommand::Describe { name, intent }) => {
            let repo = PonsRepo::open(&cwd)?;
            let view = repo.lane_describe(&name, &intent).await?;
            out.print(&view, || {
                format!("Lane {}: {}", view.lane.name, view.lane.intent)
            })
        }
        Command::Lane(LaneCommand::Rm { name }) => {
            let repo = PonsRepo::open(&cwd)?;
            repo.lane_remove(&name).await?;
            out.print(&serde_json::json!({ "removed": name }), || {
                format!("Removed lane {name}")
            })
        }
        Command::Snapshot { lane } => {
            let repo = PonsRepo::open(&cwd)?;
            let lane = match lane {
                Some(name) => Some(name),
                None => current_lane(&repo, &cwd).await?,
            };
            let outcome = repo.snapshot(lane.as_deref()).await?;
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
        Command::Land { lane } => {
            let repo = PonsRepo::open(&cwd)?;
            let name = resolve_lane(&repo, lane, &cwd).await?;
            let landed = repo.land(&name).await?;
            out.print(&landed, || {
                format!(
                    "Landed lane {} on {} at {}\n  change {}\n  lane continues with change {}",
                    landed.lane,
                    landed.trunk,
                    &landed.commit_id[..12.min(landed.commit_id.len())],
                    short(&landed.change_id),
                    short(&landed.next_change_id)
                )
            })
        }
        Command::Log { limit } => {
            let repo = PonsRepo::open(&cwd)?;
            let landings = repo.recent_landings(limit)?;
            out.print(&landings, || {
                if landings.is_empty() {
                    return "No landings yet.".to_owned();
                }
                landings
                    .iter()
                    .map(|l| {
                        let mut line = format!(
                            "{}  {}  [{}] {}",
                            &l.commit_id[..12.min(l.commit_id.len())],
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
            })
        }
    }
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

/// The lane whose working copy contains `cwd`, if any.
async fn current_lane(repo: &PonsRepo, cwd: &Path) -> Result<Option<String>> {
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
    let lanes = repo.lanes().await?;
    Ok(lanes
        .into_iter()
        .find(|v| cwd.starts_with(&v.lane.path))
        .map(|v| v.lane.name))
}

async fn resolve_lane(repo: &PonsRepo, name: Option<String>, cwd: &Path) -> Result<String> {
    if let Some(name) = name {
        return Ok(name);
    }
    match current_lane(repo, cwd).await? {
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
        out.push_str("  behind trunk: `pons land` will rebase it\n");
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

fn short(change_id: &str) -> &str {
    &change_id[..12.min(change_id.len())]
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}
