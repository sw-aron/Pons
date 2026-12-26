//! `pons`: the command-line client.
//!
//! Repo commands go through `pons_api::dispatch`: to `ponsd` when it's
//! running, otherwise in-process. `pons mcp` serves the same operations to
//! agents over MCP, and `pons daemon` manages `ponsd` as a background service.

mod mcp;
mod remote;
mod service;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use pons_api::TestedLanding;
use pons_api::chat::decisions::{self, Decision};
use pons_api::{Request, dispatch};
use pons_core::issues::{Issue, IssueRef, IssueState};
use pons_core::{Actor, CheckStatus, HandoffNote, QueueEntry, QueueStatus};
use pons_engine::{
    CheckpointList, LandOutcome, LaneView, ScanOutcome, SnapshotOutcome, SyncOutcome, TestOutcome,
    UndoOutcome,
};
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
    /// Run a background command (an agent, a preview) so that all of it can
    /// be stopped, and write its exit code to a file.
    #[cfg(windows)]
    #[command(hide = true)]
    Supervise {
        #[arg(long)]
        exit: PathBuf,
        /// Its input (default: none).
        #[arg(long)]
        stdin: Option<PathBuf>,
        /// `run` is a command line for this shell.
        #[arg(long)]
        shell: Option<String>,
        #[arg(last = true, required = true)]
        run: Vec<std::ffi::OsString>,
    },
    /// Run a sandboxed agent, with a connection to Pons of its own.
    #[command(hide = true)]
    Door {
        /// Where to listen while it runs.
        #[arg(long)]
        socket: PathBuf,
        /// Which run it is: variables for the Pons tools, as KEY=VALUE.
        #[arg(long = "var", value_name = "KEY=VALUE")]
        vars: Vec<String>,
        /// Its sandbox, as JSON.
        #[arg(long, value_name = "JSON", required_unless_present = "no_sandbox")]
        sandbox: Option<String>,
        /// Run it as it is: for Pons's tests only, refused unless real agents
        /// are forbidden and it's a test fake.
        #[arg(long, conflicts_with = "sandbox")]
        no_sandbox: bool,
        #[arg(last = true, required = true)]
        run: Vec<std::ffi::OsString>,
    },
    /// Start managing a repo with Pons (runs `git init` if needed).
    Init {
        /// Directory to initialize (default: current directory).
        path: Option<PathBuf>,
        /// Where lane working copies go (default: ~/.pons/lanes/<repo id>).
        #[arg(long, value_name = "DIR")]
        lanes_dir: Option<PathBuf>,
    },
    /// Clone a git repository, start Pons in it and add it to the list.
    Clone {
        /// The repository's URL (https or ssh) or a local path.
        url: String,
        /// Where to clone to (default: a folder named after the repo, here).
        dest: Option<PathBuf>,
    },
    /// Make a new folder, `git init` it and start Pons there.
    Create {
        /// The folder to make (must not exist yet, or be empty).
        path: PathBuf,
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
    Land {
        lane: Option<String>,
        /// Sync onto trunk and run the checks first; land only if they all pass.
        #[arg(long)]
        test: bool,
        /// Waive a secret-scan finding that is a false positive, as
        /// file:line (or a whole file). Repeatable.
        #[arg(long = "allow-secret", value_name = "FILE:LINE")]
        allow_secret: Vec<String>,
        /// Land although the lane has edits under frozen paths (paths that
        /// differ only by case, on a file system that ignores case), without
        /// them: trunk keeps its version of those paths. The owner's call;
        /// an agent run is refused it.
        #[arg(long)]
        drop_frozen_edits: bool,
        /// Start a fixer agent in the lane when landing stops: on a conflict
        /// with trunk, one that resolves it (it gets both sides' intents and
        /// diffs); with --test, also one that fixes failing checks. It never
        /// lands; land again after reviewing its work.
        #[arg(long)]
        fix: bool,
        /// Fixer agent: "claude" or "codex" (default: [fix] in pons.toml, else claude).
        #[arg(long, requires = "fix")]
        agent: Option<String>,
        /// Fixer model (default: [fix] in pons.toml).
        #[arg(long, requires = "fix")]
        model: Option<String>,
    },
    /// List earlier states (checkpoints) of a lane's current change, newest
    /// first: every snapshot is one.
    Checkpoints { lane: Option<String> },
    /// Restore a lane's files to a checkpoint (default: the previous state).
    ///
    /// The restore is itself a new snapshot, so nothing is lost and an undo
    /// can be undone (run `pons undo` again).
    Undo {
        lane: Option<String>,
        /// Commit id (or prefix) of the checkpoint, from `pons checkpoints`.
        #[arg(long, value_name = "COMMIT")]
        to: Option<String>,
    },
    /// Scan the lines a lane's change adds for likely secrets (keys, tokens,
    /// private keys). Landing runs the same scan. Default: the lane you're
    /// in, else every lane.
    Scan { lane: Option<String> },
    /// Show, set or clear a lane's handoff note: what's done, what's next,
    /// gotchas. `review` and `lane show` include it.
    Note {
        lane: String,
        /// The new note. Omit to show the current one.
        text: Option<String>,
        /// Remove the note.
        #[arg(long, conflicts_with = "text")]
        clear: bool,
        /// Who is writing it, as kind:name[@model]. Defaults to $PONS_ACTOR, else human:$USER.
        #[arg(long, env = "PONS_ACTOR")]
        actor: Option<String>,
    },
    /// The landing queue: lanes land one at a time (sync, test, land, next).
    #[command(subcommand)]
    Queue(QueueCommand),
    /// Change sets: one change made in lanes across several repos, reviewed
    /// and landed together (all or nothing). Sets live in ~/.pons/sets.toml.
    #[command(subcommand)]
    Set(SetCommand),
    /// Tasks: a recursive task tree on top of lanes, agents and change sets.
    /// Root (you or the main chat) → workers, or root → coordinators →
    /// workers; at most three agent layers. Statuses update themselves.
    #[command(subcommand)]
    Task(TaskCommand),
    /// Issues: the why before the work. Stored in the repo, work offline,
    /// and sync both ways with GitHub Issues (`pons issue sync`). Local
    /// issues show as `L3` until synced, then as `#42`.
    #[command(subcommand)]
    Issue(IssueCommand),
    /// Show which change wrote each line of a file: who (human or agent, which
    /// model), why (the intent) and from which conversation.
    ///
    /// Inside a lane, paths are relative to the lane and its unlanded edits
    /// count; elsewhere, paths are relative to the repo and trunk is used.
    Why {
        /// A file, optionally with a line: src/main.rs or src/main.rs:42.
        target: String,
        /// Look at this lane's current change.
        #[arg(long, conflicts_with = "trunk")]
        lane: Option<String>,
        /// Look at trunk even when inside a lane.
        #[arg(long)]
        trunk: bool,
    },
    /// Review a lane's change, intent first, and see whether it's ready to land.
    Review {
        lane: Option<String>,
        /// Leave out the diff.
        #[arg(long)]
        stat: bool,
    },
    /// Open lanes that change the same lines, so whichever lands second
    /// will conflict. Add-only files (`[merge] union` in pons.toml) don't
    /// count. Default: every pair; with a lane, only pairs with it.
    Overlaps { lane: Option<String> },
    /// Show what a conflicted lane collides with: each conflicted region
    /// (base, trunk, this lane), both sides' diffs, and the trunk changes
    /// (with their intents) behind the other side.
    ///
    /// With --fix, start a fixer agent in the lane with all of that. It only
    /// resolves the conflicts; land as usual after reviewing its work.
    Conflicts {
        lane: Option<String>,
        /// Start a fixer agent that resolves the conflicts.
        #[arg(long)]
        fix: bool,
        /// Fixer agent: "claude" or "codex" (default: [fix] in pons.toml, else claude).
        #[arg(long, requires = "fix")]
        agent: Option<String>,
        /// Fixer model (default: [fix] in pons.toml).
        #[arg(long, requires = "fix")]
        model: Option<String>,
    },
    /// Approve a lane's current change as a human, so it can land changes to
    /// protected paths (`[protect] paths` in trunk's pons.toml).
    ///
    /// The approval covers exactly this version: any further edit, or
    /// syncing onto a newer trunk, needs a new approval. Agents can't
    /// approve: it's refused when the actor (or $PONS_ACTOR) is an agent.
    Approve {
        lane: Option<String>,
        /// Who approves, as human:name. Defaults to $PONS_ACTOR, else human:$USER.
        #[arg(long)]
        actor: Option<String>,
    },
    /// Run the checks in trunk's pons.toml against a lane's current change.
    ///
    /// Each check runs in a throwaway checkout. A check is a shell command
    /// (passes on exit 0) or a testing agent (claude, codex or your own
    /// command) that must end with `PONS-VERDICT: pass` or `fail`:
    ///
    ///   [land]
    ///   require_checks = true
    ///
    ///   [[check]]
    ///   name = "tests"
    ///   run = "cargo test"
    ///
    ///   [[check]]
    ///   name = "tester"
    ///   agent = "claude"
    ///
    /// With --fix, a failing run starts a fixer agent in the same lane with
    /// the failures in its prompt ([fix] in pons.toml sets agent, model and
    /// max_attempts). It never lands; review its work and land as usual.
    #[command(verbatim_doc_comment)]
    Test {
        lane: Option<String>,
        /// If a check fails, start a fixer agent in the lane.
        #[arg(long)]
        fix: bool,
        /// Fixer agent: "claude" or "codex".
        #[arg(long, requires = "fix")]
        agent: Option<String>,
        /// Fixer model.
        #[arg(long, requires = "fix")]
        model: Option<String>,
    },
    /// What the agents Pons started used: tokens, time and the estimated
    /// API-equivalent cost, per lane and per
    /// agent and model.
    Cost {
        /// Only this lane.
        #[arg(long)]
        lane: Option<String>,
        /// Only runs started in the last N days.
        #[arg(long, value_name = "DAYS")]
        since: Option<u32>,
    },
    /// Ask a question about the code, answered from Pons's history: which
    /// changes wrote the relevant code, their intents, actors, threads and
    /// checks. Runs a read-only headless agent on the gathered context.
    Ask {
        question: String,
        /// Ask about this lane's current change (default: the lane you're
        /// in, else trunk).
        #[arg(long)]
        lane: Option<String>,
        /// "claude" (default) or "codex".
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Only gather and print the context (files, changes, landings); no agent.
        #[arg(long)]
        context_only: bool,
    },
    /// Show recent landings with their provenance.
    Log {
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
    /// List every tracked file in a lane's current change, or trunk.
    Files {
        lane: Option<String>,
        /// List trunk even when inside a lane.
        #[arg(long, conflicts_with = "lane")]
        trunk: bool,
    },
    /// Repos this machine's Pons knows about (`pons init` adds them).
    #[command(subcommand)]
    Repos(ReposCommand),
    /// MCP servers, skills, agents, instructions and env keys across your
    /// config and every registered repo, and whether each is in your library.
    /// Never shows secret values. Subcommands materialize the library into a
    /// repo (`apply`) and find repos that drifted from it (`drift`).
    Assets {
        #[command(subcommand)]
        command: Option<AssetsCommand>,
    },
    /// Your shared-assets library (~/.pons/library): MCP servers, skills,
    /// agents, rules and profiles that repos inherit (`pons assets apply`).
    #[command(subcommand)]
    Library(LibraryCommand),
    /// Bring plain `git commit`s made in the main checkout onto trunk.
    /// Pons does this automatically; this shows what happened.
    Adopt,
    /// Fetch the git remote and bring trunk up to date with it.
    Fetch,
    /// Push trunk to the git remote. Never forces.
    ///
    /// With --lane, save that lane's work to `pons/wip/<lane>` on the remote
    /// instead (never trunk). If the branch already moved on, a checkpoint
    /// commit with the lane's files goes on top of it: never a force push.
    Push {
        #[arg(long)]
        lane: Option<String>,
    },
    /// Show or set the repo's deploy command, which a finished queued exit
    /// runs in the main checkout after pushing trunk (`pons exit`). Unset,
    /// exits skip deploying. A host setting: agents can't change it.
    Deploy {
        /// The shell command, e.g. `./scripts/deploy.sh`.
        #[arg(long, value_name = "COMMAND", conflicts_with = "clear")]
        set: Option<String>,
        /// Remove the deploy command.
        #[arg(long)]
        clear: bool,
    },
    /// Queue an exit: when running agents are done, wrap up on its own.
    ///
    /// If everything finished cleanly it finishes: tests and lands each
    /// finished agent lane, the main chat updates docs and issues, trunk is
    /// pushed and the deploy command (`pons deploy`) runs. If something
    /// can't finish (failing checks, a conflict, a failed or blocked agent)
    /// it pauses: the main chat writes handoff notes and the unfinished
    /// lanes are saved to `pons/wip/<lane>`. Needs ponsd.
    #[command(subcommand)]
    Exit(ExitCommand),
    /// Take a landing back off trunk and put its change back in the lane
    /// (the newest landing from the lane unless --change). Refused once the
    /// landing is on the remote or trunk has moved past it; never forces.
    Unland {
        /// The lane the change was landed from.
        lane: String,
        /// The landed change id (default: the lane's most recent landing).
        #[arg(long)]
        change: Option<String>,
    },
    /// Add a git remote (`git remote add`) so fetch and push have somewhere
    /// to go. Doesn't fetch or change authority.
    AddRemote {
        /// The remote's URL, e.g. git@github.com:me/repo.git.
        url: String,
        /// The remote's name (default: origin).
        #[arg(long)]
        name: Option<String>,
    },
    /// Show or change who owns trunk.
    ///
    /// git: the remote (e.g. GitHub) is the source of truth; landing fetches
    /// first and pushes after. local: Pons is the source of truth; the remote
    /// is a mirror that moves when you `pons push`.
    ///
    /// --land-via pr: under git authority, landing stays local (instant, and
    /// lanes can sync onto it) and `pons publish` sends each landing to the
    /// remote through a pull request with a squash merge, for protected
    /// branches. --land-via push (the default) pushes trunk on every land.
    Authority {
        #[arg(value_enum)]
        set: Option<AuthorityArg>,
        /// Which git remote to sync with (default: origin).
        #[arg(long)]
        remote: Option<String>,
        /// How landings reach the remote: push trunk, or pull requests.
        #[arg(long, value_enum)]
        land_via: Option<LandViaArg>,
    },
    /// Publish local landings through pull requests (`--land-via pr`).
    ///
    /// Oldest first, a batch at a time: the queued landings (up to --batch)
    /// go to one branch and one pull request (`gh pr create`), and once every
    /// check, including every check the trunk's branch rules require, has
    /// passed, it's squash-merged with each landing's trailers in the
    /// message. The squash commit replaces those landings on trunk (same
    /// change ids and provenance), and later landings are rebased onto it.
    /// Without --wait, goes as far as it can without waiting on CI; run it
    /// again later. Needs the GitHub CLI (`gh`).
    Publish {
        /// Keep polling CI until everything is published or something fails.
        #[arg(long, conflicts_with = "status")]
        wait: bool,
        /// With --wait: give up after this many seconds.
        #[arg(long, default_value_t = 1800, value_name = "SECS")]
        timeout: u64,
        /// With --wait: seconds between polls.
        #[arg(long, default_value_t = 10, value_name = "SECS")]
        interval: u64,
        /// Only show what's waiting to be published (doesn't contact GitHub).
        #[arg(long)]
        status: bool,
        /// The most landings one pull request carries; 1 publishes each
        /// landing in its own pull request.
        #[arg(long, default_value_t = pons_api::DEFAULT_BATCH, value_name = "N",
              value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
        batch: usize,
    },
    /// Show or change copy-on-write lanes.
    ///
    /// When on (the default), a new lane is an instant clone of the main
    /// checkout on filesystems that support it (APFS, btrfs, XFS): almost no
    /// time or disk, and ignored build output comes along so builds start
    /// warm. Elsewhere lanes get a normal checkout. `PONS_COW=off` overrides.
    LaneClone {
        #[arg(value_enum)]
        set: Option<OnOff>,
        /// Top-level folders to leave out of clones, comma separated
        /// (e.g. `target`). Pass an empty string to clear.
        #[arg(long)]
        skip: Option<String>,
    },
    /// Show or change build output cleanup.
    ///
    /// When on (the default), a lane's build output is deleted in the
    /// background once it's finished: landed, nothing unlanded left, no
    /// agent running or queued. `--paths` sets what counts, as
    /// `<folder>/<entry>` rules: the folder name matches at any depth and
    /// only the entry inside it goes (`target/debug`, `target/*-*/release`,
    /// `node_modules/*[package.json]` for folders holding package.json),
    /// never the folder. `--reset` goes back to the default list. Changing
    /// it is the owner's.
    LaneCleanup {
        #[arg(value_enum)]
        set: Option<OnOff>,
        /// Build output rules, comma separated (e.g.
        /// `target/debug,target/release`). Pass an empty string to delete
        /// nothing.
        #[arg(long, conflicts_with = "reset")]
        paths: Option<String>,
        /// Back to the default list.
        #[arg(long)]
        reset: bool,
    },
    /// Show or change the build cache, and how much it holds.
    ///
    /// Off unless you turn it on for the repo. When on, a finished lane's
    /// Cargo profile folders (`target/debug`, ...) are kept as a seed when
    /// cleanup takes them out, and new lanes and checks start from a
    /// copy-on-write clone of it, with the repo's own crates left for cargo
    /// to build again (it reuses the dependencies). Agent runs, checks and
    /// previews also use sccache if it's installed (Pons doesn't install
    /// it), with a cache folder, cap and server of Pons's own. Nothing is
    /// shared while agents run in a sandbox. `--max-gb` caps each part (the
    /// seed, sccache's folder). Turning it off deletes what it holds.
    /// Changing it is the owner's.
    BuildCache {
        #[arg(value_enum)]
        set: Option<OnOff>,
        /// The most each part may hold, in GB (default 20).
        #[arg(long)]
        max_gb: Option<u64>,
    },
    /// Start coding agents in their own lanes and watch them work.
    #[command(subcommand)]
    Agent(AgentCommand),
    /// The repo's main chat: a Claude Code conversation that works only
    /// through Pons (lanes, agents, review, test, land, issues). Each message
    /// runs as one turn; messages sent during a turn queue behind it.
    /// `--general` talks to the general chat instead: one not tied to a
    /// repo (its workspace is ~/.pons/general).
    Chat(ChatArgs),
    /// Compatibility controls for existing cross-project watches and messages.
    /// Use `pons chat threads` for independent conversations.
    #[command(subcommand)]
    General(GeneralCommand),
    /// Lane previews: run a lane's dev server on its own port to try a
    /// change before landing it. The command is `[preview] run` in the
    /// lane's pons.toml (the port is in $PORT), else package.json's `dev`
    /// script, or --cmd.
    #[command(subcommand)]
    Preview(PreviewCommand),
    /// Secrets broker: values live in the OS keychain, agents get references,
    /// and Pons injects values only into processes it starts. No command
    /// prints a value; use `pons secret run -- <cmd>`.
    #[command(subcommand)]
    Secret(SecretCommand),
    /// MCP connections: remote (HTTP) MCP servers for the chats and agents
    /// of the repos you choose. Names, URLs and access live in
    /// ~/.pons/mcp-connections.toml; tokens stay in the OS keychain (a Pons
    /// secret for now, OAuth sign-in later) and only ponsd uses them: chats
    /// and agents call the tools through Pons. Granting a repo is yours alone.
    #[command(subcommand)]
    McpConnection(McpConnectionCommand),
    /// Connectors: the MCP servers your Claude Code and Codex use (their own
    /// configs), with Connected / Needs sign-in status. Sign in runs the
    /// CLI's own `mcp login` (it opens your browser and keeps the tokens
    /// where it reads them); Pons never sees a token.
    #[command(subcommand)]
    Connector(ConnectorCommand),
    /// Git accounts, one per repo: who commits, pushes, fetches and opens
    /// pull requests. Non-secret fields in ~/.pons/accounts.toml, tokens in
    /// the OS keychain; nothing prints a token, and nothing touches your
    /// global git or gh config.
    #[command(subcommand)]
    Account(AccountCommand),
    /// The Pons GitHub App: short-lived installation tokens instead of your
    /// personal token, comments from the Pons bot, Pons checks as GitHub
    /// check runs, and webhook events. Created in one click from your
    /// browser; its private key and secrets stay in the OS keychain.
    #[command(subcommand, name = "github-app")]
    GithubApp(GithubAppCommand),
    /// Serve Pons to agents over MCP on stdin/stdout.
    Mcp {
        /// Use this run's connection to Pons (for agents in a sandbox).
        #[arg(long, value_name = "SOCKET", hide = true)]
        door: Option<PathBuf>,
        /// Enforce the chat policy through ponsd, bound to this session by Pons.
        #[arg(long, value_name = "SESSION_ID")]
        enforce: Option<String>,
        /// Require the original Codex lane environment before serving tools.
        #[arg(long, hide = true, conflicts_with_all = ["door", "enforce"])]
        lane_binding: Option<String>,
    },
    /// Manage ponsd, the background daemon.
    #[command(subcommand)]
    Daemon(DaemonCommand),
    /// The command line tools bundled in Pons.app: link `pons` onto your
    /// PATH (adding it to your shell profile when needed), or remove it.
    #[command(subcommand)]
    Cli(CliCommand),
    /// Remote access to ponsd: device tokens and status.
    #[command(subcommand)]
    Remote(RemoteCommand),
    /// Use an always-on Pons cloud host: connect, list its repos, have it
    /// clone one, clone one from it (the host stays the source of truth).
    #[command(subcommand)]
    Cloud(CloudCommand),
    /// Your other machines (#134): pair them over Tailscale and choose
    /// which repos' checks run on them. Owner actions; agents can only list.
    #[command(subcommand)]
    Device(DeviceCommand),
    /// Your machines (L117): the other computers on your Tailscale account
    /// with Pons, which connect by themselves.
    Machines {
        #[command(subcommand)]
        command: Option<MachinesCommand>,
    },
    /// The disk guard: free space on the volumes holding lanes and main
    /// checkouts. Below the warning line (default 15% or 30 GB, whichever
    /// is smaller) it tells you; below the action line (8% or 15 GB) it
    /// cleans finished lanes' build output, oldest first, and refuses new
    /// agents if that isn't enough. Changing it is the owner's.
    #[command(subcommand)]
    DiskGuard(DiskGuardCommand),
    /// What lanes take on disk: each lane's source, build output and
    /// private notes, its status, and what cleanup would free; plus the
    /// trash and the private-notes archive. Answers from the last
    /// measurement (ponsd measures again in the background when it's more
    /// than 15 minutes old). Sizes are allocated blocks, so copy-on-write
    /// clones make them "up to"; on APFS the figure that only the lane
    /// holds is shown too. Clean with `pons lane clean`, remove with
    /// `pons lane rm`.
    Storage {
        /// Measure again now and wait for it.
        #[arg(long)]
        refresh: bool,
    },
    /// Notifications (agent finished, checks failed, lane ready, approval
    /// needed, landed, queue failed): which kinds are on. The app and ponsd's
    /// /v1/events follow these settings (~/.pons/notify.toml).
    #[command(subcommand)]
    Notify(NotifyCommand),
    /// Red trunk after a merge (#166): after `pons publish` merges, ponsd
    /// watches CI on the remote trunk; when it goes red, every connected
    /// device (this Mac's app, paired Macs, paired phones) is told which
    /// checks failed and which landings are suspects, and the owner can
    /// revert the culprit as a new landing. Agents can only propose.
    #[command(subcommand)]
    Trunk(TrunkCommand),
}

#[derive(Subcommand)]
enum TrunkCommand {
    /// Trunk's last known CI state, the open red alert (failed checks,
    /// suspects, likely culprit) and revert proposals.
    Status {
        /// Look at GitHub now (and raise the alert if trunk just went red).
        #[arg(long)]
        check: bool,
    },
    /// Red-trunk alerts raised here or received from paired machines,
    /// newest first.
    Alerts {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Propose reverting a red trunk's culprit (or TARGET). Records the
    /// proposal for the owner; reverts nothing.
    ProposeRevert {
        /// A suspect's sha, change id, lane or #PR (default: the culprit).
        target: Option<String>,
        /// Why (shown to the owner).
        #[arg(long)]
        reason: Option<String>,
        /// Who proposes: kind:name[@model]. Defaults to $PONS_ACTOR.
        #[arg(long)]
        actor: Option<String>,
    },
    /// Owner only: revert the culprit (or TARGET) as a new landing: a
    /// `revert-<sha>` lane with its changes undone, tested, landed and
    /// published. Refused for agents, and unless the repo lands through
    /// pull requests (`pons authority --land-via pr`).
    Revert {
        /// A suspect's sha, change id, lane or #PR, or any trunk commit's
        /// sha (default: the culprit).
        target: Option<String>,
        /// Land without running the checks (refused when the repo
        /// requires them).
        #[arg(long)]
        no_test: bool,
        /// Land only; publish later with `pons publish`.
        #[arg(long)]
        no_publish: bool,
    },
}

#[derive(Subcommand)]
enum MachinesCommand {
    /// Your machines: connected or not, and their projects (the default).
    List,
    /// Let a machine back in that you removed here with `pons remote token
    /// revoke` or in Settings > Paired devices. Owner only.
    Allow {
        /// Its name or id (see `pons machines`).
        machine: String,
    },
    /// Choose the machine the General chat lives on; the others open the same
    /// one. Each keeps the history it has. Owner only.
    General {
        /// Its name or id (see `pons machines`).
        machine: String,
    },
}

#[derive(Subcommand)]
enum DeviceCommand {
    /// On the host: make a one-time join code for a new machine (works
    /// once, for ten minutes). Run what it prints on the new machine.
    Code {
        /// This host's URL as devices reach it (default: the tailnet URL
        /// from `pons remote status`).
        #[arg(long)]
        url: Option<String>,
    },
    /// On the new machine: join the host that made the code. This machine's
    /// ponsd must serve the tailnet (`pons daemon serve-remote --tailscale`).
    Join {
        /// The code from `pons device code` (pons://device?...).
        code: String,
        /// A name for this machine (default: its hostname).
        #[arg(long)]
        name: Option<String>,
        /// This machine's ponsd URL as the host reaches it (default: its
        /// tailnet URL).
        #[arg(long)]
        url: Option<String>,
    },
    /// Add a machine you reach with ssh (not everything is on the
    /// tailnet): an alias from ~/.ssh/config or user@host[:port]. Uses your
    /// ssh keys, agent and config with BatchMode (no prompts; Pons stores no
    /// passwords or keys). Works with macOS, Linux and Windows (OpenSSH).
    AddSsh {
        target: String,
        /// A name for it (default: its hostname).
        #[arg(long)]
        name: Option<String>,
    },
    /// Paired devices: online or not, labels, the latest check run.
    List {
        /// Poll every device now instead of using the last poll.
        #[arg(long)]
        probe: bool,
    },
    /// Forget a device (it is also told to revoke the host's token).
    Rm { name: String },
    /// Rename a device (routing rules follow it).
    Rename { name: String, new_name: String },
    /// Add or remove your own labels (e.g. fast, builds).
    Label {
        name: String,
        #[arg(long = "add", value_name = "LABEL")]
        add: Vec<String>,
        #[arg(long = "remove", value_name = "LABEL")]
        remove: Vec<String>,
    },
    /// Show or set where this repo's checks run: device names,
    /// label:<label> or local, in order of preference. The first online
    /// match runs them; with none, they run here.
    Route {
        /// Preferred targets, e.g. --checks studio --checks label:macos.
        #[arg(long = "checks", value_name = "TARGET")]
        checks: Vec<String>,
        /// Remove the rule (checks run here).
        #[arg(long)]
        clear: bool,
    },
}

#[derive(Subcommand)]
enum GithubAppCommand {
    /// Whether the app is set up, its owner, which secrets are in the
    /// keychain (never their values), events and recent activity.
    Status,
    /// The app's installations, the repos each reaches, and which of this
    /// machine's repos are covered.
    Installations,
    /// Create the app with GitHub's manifest flow: opens your browser on a
    /// prefilled "new GitHub App" page; press "Create GitHub App" there.
    /// Owner only, on this machine (no MCP tool).
    Create {
        /// Create it under this organization instead of your account.
        #[arg(long)]
        org: Option<String>,
        /// The app's name on GitHub (unique there, at most 34 characters).
        /// Default "Pons <random suffix>"; you can change it on GitHub's page.
        #[arg(long)]
        name: Option<String>,
        /// A public https:// URL that reaches ponsd's /v1/github/webhook
        /// (cloud host or Tailscale Funnel). Without one Pons polls.
        #[arg(long)]
        webhook_url: Option<String>,
        /// Print the URL instead of opening the browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Open the page that installs the app on your repos (or prints it).
    Install {
        #[arg(long)]
        no_browser: bool,
    },
    /// Forget the app here (config and keychain items). Delete it on
    /// GitHub afterwards at the printed settings page. Owner only.
    Remove,
    /// Set the public webhook URL (`--off` to go back to polling).
    Webhook {
        #[arg(conflicts_with = "off", required_unless_present = "off")]
        url: Option<String>,
        #[arg(long)]
        off: bool,
    },
    /// Let another GitHub user's events re-run checks (by their stable
    /// id). Empty by default; the owner of a personal app is always
    /// trusted. For an organization's app, add your own login. Owner only.
    Trust { login: String },
    /// Remove a login (or id) from the trusted list. Owner only.
    Untrust { login: String },
    /// Post the check results recorded for a commit (default: the remote's
    /// trunk) as GitHub check runs. Pons does this after every push.
    PostChecks {
        #[arg(long)]
        commit: Option<String>,
    },
}

#[derive(Subcommand)]
enum DiskGuardCommand {
    /// Free space on each volume, the thresholds, what finished lanes'
    /// build output would free, and whether agent starts are refused.
    Show {
        /// Work out what's reclaimable now even where free space is fine.
        #[arg(long)]
        reclaimable: bool,
    },
    /// Clean finished lanes' build output now on every volume below the
    /// warning line, oldest first, until it's back above it.
    Clean,
    /// Change the thresholds or switch the guard on or off (the owner's).
    /// A percentage or size of 0 is left out; both 0 turns that level off.
    Set {
        #[arg(value_enum)]
        state: Option<OnOff>,
        /// Warn below this percentage of the volume free.
        #[arg(long)]
        warn_percent: Option<f64>,
        /// Warn below this many GB free.
        #[arg(long)]
        warn_gb: Option<f64>,
        /// Clean finished lanes below this percentage free.
        #[arg(long)]
        act_percent: Option<f64>,
        /// Clean finished lanes below this many GB free.
        #[arg(long)]
        act_gb: Option<f64>,
        /// Back to the default thresholds, and on.
        #[arg(long)]
        reset: bool,
    },
    /// Let agents start even though free space is below the action line,
    /// for a while (the owner's).
    Override {
        /// How long, in minutes.
        #[arg(long, default_value_t = pons_api::disk_guard::DEFAULT_OVERRIDE_MINUTES, conflicts_with = "end")]
        minutes: u64,
        /// End the override now.
        #[arg(long)]
        end: bool,
    },
}

#[derive(Subcommand)]
enum NotifyCommand {
    /// Every notification kind and whether it's on.
    List,
    /// Switch a kind on or off: agent_finished, checks_failed, lane_ready,
    /// approval_needed, landed, queue_failed, task_status, chat_reply,
    /// chat_approval, trunk_red, lanes_overlap or disk_space.
    Set {
        kind: String,
        #[arg(value_enum)]
        state: OnOff,
    },
    /// Show a sample notification of a kind (default agent_finished).
    Test {
        kind: Option<String>,
        /// Build it without showing it.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum RemoteCommand {
    /// Device tokens for remote clients (the phone app, other machines).
    #[command(subcommand)]
    Token(TokenCommand),
    /// Show whether ponsd serves remote clients, the config and the tokens.
    Status,
    /// Per-user permissions for remote callers (~/.pons/permissions.toml).
    #[command(subcommand)]
    User(UserCommand),
    /// Phones that get push notifications (they turn pushes on themselves,
    /// from the app).
    #[command(subcommand)]
    Push(PushCommand),
    /// Check whether a principal may do an action: read, write, agent-start,
    /// land, publish, approve, settings, secrets, tokens or shell.
    Can {
        /// A token name, email:<address>, local or *.
        principal: String,
        action: String,
        /// The repo to check in (per-repo overrides apply).
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Cap by this token scope (default: the named token's own scope).
        #[arg(long, value_enum)]
        scope: Option<ScopeArg>,
    },
}

#[derive(Subcommand)]
enum PushCommand {
    /// Phones registered for pushes, with the device token that registered
    /// each (push tokens masked).
    List,
    /// Stop pushes to a phone (it can turn them on again from the app while
    /// its device token is valid; revoke the token to cut it off).
    Rm {
        /// Phone id from `pons remote push list`.
        id: String,
    },
}

#[derive(Subcommand)]
enum UserCommand {
    /// Roles by principal, globally and per repo.
    List,
    /// Give a principal a role: viewer (reads), contributor (lanes, notes,
    /// issues, scoped agents), maintainer (land, checks, queue, push/publish,
    /// any agent) or owner (approve, settings, secrets, tokens, shell). The token
    /// scope still caps it.
    Set {
        /// A token name, email:<address> (a Cloudflare Access identity), or *
        /// (everyone without an entry).
        principal: String,
        #[arg(long, value_enum)]
        role: RoleArg,
        /// Only in this repo.
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Remove a principal's entry (globally, or in one repo).
    Rm {
        principal: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum RoleArg {
    Viewer,
    Contributor,
    Maintainer,
    Owner,
}

impl From<RoleArg> for pons_core::permissions::Role {
    fn from(r: RoleArg) -> Self {
        match r {
            RoleArg::Viewer => Self::Viewer,
            RoleArg::Contributor => Self::Contributor,
            RoleArg::Maintainer => Self::Maintainer,
            RoleArg::Owner => Self::Owner,
        }
    }
}

#[derive(Subcommand)]
enum TokenCommand {
    /// Create a token. It's printed once; only its hash is stored.
    Create {
        /// Device name, e.g. phone. Approvals over remote are recorded as human:<name>.
        #[arg(long)]
        name: String,
        /// read: no changes; write: everything but admin requests; admin: also
        /// approvals of protected paths and authority changes.
        #[arg(long, value_enum, default_value_t = ScopeArg::Read)]
        scope: ScopeArg,
    },
    /// List tokens, i.e. paired devices: id, name, kind (phone, machine,
    /// other), scope, last seen (and from where) and push registrations;
    /// never the secrets.
    List,
    /// Revoke a token by id (or by name when it's unique). Takes effect
    /// immediately; its phones' push registrations are forgotten too.
    Revoke { id: String },
    /// Rename a token's device. Its permissions.toml entries and push
    /// registrations follow the new name.
    Rename {
        /// Token id (or its name, when unique).
        id: String,
        /// The new name: 1-64 letters, digits, '-', '_' or '.'.
        name: String,
    },
    /// Change a token's access (its scope): read, write or admin. Takes
    /// effect on its next request.
    Scope {
        /// Token id (or its name, when unique).
        id: String,
        #[arg(value_enum)]
        scope: ScopeArg,
    },
    /// Store a token made elsewhere (pons_ + 64 hex digits, e.g. a cloud
    /// host's deploy secret), replacing any token with the same name. The
    /// token is read from stdin or --from-env; only its hash is kept.
    Import {
        #[arg(long)]
        name: String,
        #[arg(long, value_enum, default_value_t = ScopeArg::Read)]
        scope: ScopeArg,
        /// Read the token from this environment variable instead of stdin.
        #[arg(long, value_name = "VAR")]
        from_env: Option<String>,
    },
}

#[derive(Subcommand)]
enum CloudCommand {
    /// Connect to a cloud host. Tests the connection first, then keeps the
    /// URL in ~/.pons/cloud.toml and the device token (stdin, or
    /// --token-env) in the OS keychain.
    Connect {
        /// The host's base URL: http://pons-cloud.<tailnet>.ts.net:7878 on
        /// Tailscale, or https://pons.example.com behind Cloudflare.
        url: String,
        /// A name for the host (default: cloud).
        #[arg(long)]
        host: Option<String>,
        /// Read the device token from this environment variable instead of stdin.
        #[arg(long, value_name = "VAR")]
        token_env: Option<String>,
        /// Cloudflare Access service token client id, when the host is behind Access.
        #[arg(long, value_name = "ID")]
        cf_client_id: Option<String>,
        /// Environment variable holding the Access service token's client secret.
        #[arg(long, value_name = "VAR")]
        cf_secret_env: Option<String>,
    },
    /// Connected hosts: reachable or not, version, and who the token is.
    Status {
        #[arg(long)]
        host: Option<String>,
    },
    /// Forget a host and delete its secrets from the keychain.
    Disconnect {
        #[arg(long)]
        host: Option<String>,
    },
    /// The repos on a host.
    Repos {
        #[arg(long)]
        host: Option<String>,
    },
    /// Have the host clone a git URL with its own credentials and serve it
    /// (needs the owner role on the host).
    HostClone {
        /// The repository's URL (https, ssh or git@).
        url: String,
        /// Its name on the host (default: from the URL).
        #[arg(long = "as", value_name = "NAME")]
        name: Option<String>,
        #[arg(long)]
        host: Option<String>,
    },
    /// Clone a repo from the host to this machine. Its remote is `cloud`
    /// and the host owns trunk: landing here pushes there (owner role on the
    /// host), `pons fetch` brings in what landed there.
    Clone {
        /// The repo's name on the host (see `pons cloud repos`).
        repo: String,
        /// Where to clone to (default: a folder named after the repo, here).
        dest: Option<PathBuf>,
        #[arg(long)]
        host: Option<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ScopeArg {
    Read,
    Write,
    Admin,
}

impl From<ScopeArg> for pons_core::remote::Scope {
    fn from(s: ScopeArg) -> Self {
        match s {
            ScopeArg::Read => Self::Read,
            ScopeArg::Write => Self::Write,
            ScopeArg::Admin => Self::Admin,
        }
    }
}

#[derive(Subcommand)]
enum LaneCommand {
    /// Create a lane starting from trunk.
    New {
        name: String,
        /// What this change is for. Becomes the commit message.
        #[arg(short, long, required_unless_present = "issue")]
        intent: Option<String>,
        /// The issue this lane works on (`42`, `#42` or `L3`). Without
        /// --intent, its title is the intent. Landing the lane comments on
        /// the issue (and closes it, in push mode).
        #[arg(long, value_name = "ISSUE")]
        issue: Option<String>,
        /// Who is working here, as kind:name[@model], e.g. agent:claude@claude-opus-5-5.
        /// Defaults to $PONS_ACTOR, else human:$USER.
        #[arg(long, env = "PONS_ACTOR")]
        actor: Option<String>,
        /// Link or id of the conversation driving this lane. Defaults to
        /// $PONS_THREAD, else the T3 Code thread this runs in.
        #[arg(long)]
        thread: Option<String>,
        /// Limit the lane to paths matching this glob (repeatable), e.g.
        /// `src/auth/**` or `docs/*.md`. Files outside become read-only in
        /// the lane, and changes to them can't land.
        #[arg(long, value_name = "GLOB")]
        scope: Vec<String>,
        /// Make the scope a lock: no other lane's exclusive scope may overlap it.
        #[arg(long, requires = "scope")]
        exclusive: bool,
    },
    /// Show or change the paths a lane may change.
    ///
    /// With no options, shows the scope. Globs: `*` within a folder, `**`
    /// across folders; a folder means everything in it.
    Scope {
        name: String,
        /// Replace the scope with these globs.
        #[arg(long, value_name = "GLOB", num_args = 1.., conflicts_with = "clear")]
        set: Option<Vec<String>>,
        /// Remove the scope (the lane may change anything; releases its lock).
        #[arg(long)]
        clear: bool,
        /// Make the scope a lock between lanes.
        #[arg(long, conflicts_with_all = ["shared", "clear"])]
        exclusive: bool,
        /// Make the scope shared (not a lock).
        #[arg(long, conflicts_with = "clear")]
        shared: bool,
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
    /// Remove a lane and delete its working copy. Its private folder
    /// (`.pons-private/`) is archived under `~/.pons/private/<repo id>/`.
    Rm {
        name: String,
        /// Only if it's finished: landed, nothing unlanded, no agent,
        /// follow-up or preview. Checked at the moment of removal, under
        /// the lane's lock.
        #[arg(long)]
        if_finished: bool,
    },
    /// Delete build output from a lane, or from every finished lane.
    ///
    /// Build output is what the repo's list names inside build folders
    /// (`pons lane-cleanup`; by default `target/debug`, `target/release`,
    /// `target/<triple>/debug`, installed packages in `node_modules`, ...),
    /// and only where git ignores it and tracks nothing. Never a whole
    /// folder: anything else in `target/` stays, as do source, tracked
    /// files and the private folder. Lanes with unlanded work, conflicts, or an agent running
    /// or queued are left alone. Pons does this on its own when a lane
    /// lands (unless `pons lane-cleanup off`).
    Clean {
        /// The lane to clean.
        #[arg(required_unless_present = "finished", conflicts_with = "finished")]
        name: Option<String>,
        /// Every lane that landed and has nothing unlanded left.
        #[arg(long)]
        finished: bool,
        /// Only show what would be deleted and how much.
        #[arg(long)]
        dry_run: bool,
    },
    /// What a lane costs on disk, or every lane with none named: files,
    /// folders, bytes, blocks where the file system reports them, build
    /// output separately, jj's stat cache and the git index.
    ///
    /// Copy-on-write clones share blocks, so allocated sizes (what `du`
    /// adds up) overstate a cloned lane. On APFS the report adds up each
    /// file's private size (blocks no other file shares); on ext4 there
    /// are no clones, so allocated is real; on btrfs or XFS it can't tell
    /// and says so. File system records per file aren't counted: the file
    /// and folder counts stand for them. Reads only.
    Cost {
        /// The lane to measure. Omit for every lane.
        name: Option<String>,
    },
}

#[derive(Subcommand)]
enum IssueCommand {
    /// Open an issue (local until `pons issue sync`).
    New {
        #[arg(short, long)]
        title: String,
        #[arg(short, long, default_value = "")]
        body: String,
        /// A label, e.g. "P1: high" (repeatable).
        #[arg(short, long = "label", value_name = "LABEL")]
        labels: Vec<String>,
        #[arg(short, long)]
        milestone: Option<String>,
        /// GitHub login to assign.
        #[arg(short, long)]
        assignee: Option<String>,
        /// Who opens it, as kind:name[@model]. Defaults to $PONS_ACTOR, else human:$USER.
        #[arg(long, env = "PONS_ACTOR")]
        actor: Option<String>,
    },
    /// List issues, open ones by default.
    List {
        #[arg(long, value_enum, default_value = "open")]
        state: IssueStateArg,
        #[arg(short, long)]
        label: Option<String>,
        #[arg(short, long)]
        milestone: Option<String>,
    },
    /// Show an issue with its comments.
    Show {
        /// `42`, `#42` or `L3`.
        issue: String,
    },
    /// Change an issue's title, body, labels, milestone or assignee.
    Edit {
        issue: String,
        #[arg(short, long)]
        title: Option<String>,
        #[arg(short, long)]
        body: Option<String>,
        #[arg(long = "add-label", value_name = "LABEL")]
        add_labels: Vec<String>,
        #[arg(long = "remove-label", value_name = "LABEL")]
        remove_labels: Vec<String>,
        /// Set the milestone ("" removes it).
        #[arg(short, long)]
        milestone: Option<String>,
        /// Set the assignee ("" removes it).
        #[arg(short, long)]
        assignee: Option<String>,
    },
    /// Comment on an issue.
    Comment {
        issue: String,
        #[arg(short, long)]
        body: String,
        /// Who is commenting, as kind:name[@model]. Defaults to $PONS_ACTOR, else human:$USER.
        #[arg(long, env = "PONS_ACTOR")]
        actor: Option<String>,
    },
    /// Close an issue.
    Close {
        issue: String,
        /// Also leave this comment.
        #[arg(short, long)]
        comment: Option<String>,
        #[arg(long, env = "PONS_ACTOR")]
        actor: Option<String>,
    },
    /// Reopen a closed issue.
    Reopen { issue: String },
    /// Sync both ways with GitHub Issues through `gh`: pull every issue
    /// (open and closed, labels, milestone, comments), create local-only
    /// issues on GitHub, and push local edits, comments and state changes.
    /// A field changed on both sides goes to the later writer; nothing is
    /// deleted.
    Sync,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum IssueStateArg {
    Open,
    Closed,
    All,
}

impl IssueStateArg {
    fn filter(self) -> Option<IssueState> {
        match self {
            IssueStateArg::Open => Some(IssueState::Open),
            IssueStateArg::Closed => Some(IssueState::Closed),
            IssueStateArg::All => None,
        }
    }
}

#[derive(Subcommand)]
enum QueueCommand {
    /// Add lanes to the end of the queue (re-adding a failed lane retries it).
    Add {
        #[arg(required = true)]
        lanes: Vec<String>,
    },
    /// Show the queue in landing order.
    List,
    /// Take a lane out of the queue.
    Rm { lane: String },
    /// Land queued lanes one at a time: sync onto trunk, run the checks if
    /// the repo has any, land if green. A lane that fails stays queued as
    /// failed, with the reason, and the run moves on. Runs here, not in the
    /// daemon, like `pons test`.
    Run,
}

#[derive(Subcommand)]
enum SetCommand {
    /// Create a lane with the set's name in each repo, sharing one set id
    /// and intent. All lanes are made, or none.
    New {
        /// Set name, also the lane name in every repo.
        name: String,
        /// What the change is for, across all repos.
        #[arg(short, long)]
        intent: String,
        /// A registered repo name (`pons repos list`) or a path. Repeat for
        /// each repo (at least two).
        #[arg(long = "repo", required = true, value_name = "REPO")]
        repos: Vec<String>,
        /// Who is working, as kind:name[@model]. Defaults to $PONS_ACTOR, else human:$USER.
        #[arg(long, env = "PONS_ACTOR")]
        actor: Option<String>,
        /// Link or id of the conversation driving this change.
        #[arg(long)]
        thread: Option<String>,
        /// Limit every lane to paths matching this glob (repeatable).
        #[arg(long, value_name = "GLOB")]
        scope: Vec<String>,
        /// Make the scope a lock in each repo.
        #[arg(long, requires = "scope")]
        exclusive: bool,
    },
    /// Add an existing lane in another repo to a set.
    Attach {
        /// Set id or name.
        set: String,
        /// Registered repo name or path.
        #[arg(long)]
        repo: String,
        /// The lane (default: the set's name).
        #[arg(long)]
        lane: Option<String>,
    },
    /// Take a repo's lane out of a set. The lane itself is kept.
    Detach {
        set: String,
        /// Registered repo name or path.
        #[arg(long)]
        repo: String,
    },
    /// List change sets, newest first.
    List,
    /// One combined review across the set's repos: changes, checks,
    /// approvals, scope, secrets and conflicts per repo, and whether the set
    /// is ready to land.
    Status { set: String },
    /// Land every lane of the set, or none: sync and run each repo's checks
    /// first, land only if all are ready, and roll back the repos already
    /// landed if a later one fails. PR-mode repos get cross-linked pull
    /// requests. Runs here, not in the daemon.
    Land {
        set: String,
        /// PR mode: don't open the pull requests now (`pons publish` later).
        #[arg(long)]
        no_publish: bool,
    },
    /// Forget a set. Its lanes and landings are kept.
    Rm { set: String },
}

#[derive(Subcommand)]
enum TaskCommand {
    /// Create a root task (layer 1): you or the main chat own it and split
    /// it into workers, or do it yourselves in its own lane.
    New {
        /// What the task is for.
        goal: String,
        /// The root's own lane (attached if it exists, else created).
        #[arg(long)]
        lane: Option<String>,
        /// Task-level step once the sub-tasks are done: tester, reviewer
        /// (repeatable, in order). None for a small task.
        #[arg(long = "step", value_name = "ROLE")]
        steps: Vec<String>,
        /// Attempts per problem in this tree (default: the agent settings'
        /// max_attempts, 2).
        #[arg(long)]
        max_attempts: Option<u32>,
        /// Soft cap on concurrent agents while this tree runs (warns only).
        #[arg(long)]
        max_agents: Option<u32>,
        /// Limit the tree's lanes to paths matching this glob (repeatable).
        #[arg(long, value_name = "GLOB")]
        scope: Vec<String>,
        /// Who is creating it, as kind:name[@model]. Defaults to $PONS_ACTOR, else human:$USER.
        #[arg(long, env = "PONS_ACTOR")]
        actor: Option<String>,
    },
    /// Split a task into sub-tasks and start an agent on each, in its own
    /// lane: workers, or (under a root task, with --coordinator)
    /// coordinators that split their sub-task across their own workers.
    Split {
        /// The task to split (`t1` or `1`).
        task: String,
        /// A sub-task's goal (repeatable: one sub-task each).
        #[arg(short, long = "goal", required = true, value_name = "GOAL")]
        goals: Vec<String>,
        /// Make the sub-tasks coordinators instead of workers.
        #[arg(long)]
        coordinator: bool,
        /// Lane name, for a single sub-task (default: its id).
        #[arg(long)]
        lane: Option<String>,
        /// Limit each sub-task's lane to paths matching this glob (repeatable).
        #[arg(long, value_name = "GLOB")]
        scope: Vec<String>,
        /// A coordinator's task-level steps (tester, reviewer; repeatable).
        #[arg(long = "step", value_name = "ROLE", requires = "coordinator")]
        steps: Vec<String>,
        /// "claude" or "codex" (default: the agent settings pick).
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// low, medium, high, xhigh or max (default: the agent settings').
        #[arg(long)]
        effort: Option<String>,
        /// A tier label, recorded on the sub-tasks and their runs.
        #[arg(long)]
        tier: Option<String>,
    },
    /// One task with its sub-tasks, statuses, attempts and next step.
    Status { task: String },
    /// Every task in this repo as a tree.
    Tree,
    /// Start a task's next task-level step (tester, reviewer) on its
    /// combined result once every sub-task is done, or mark it done/failed.
    Step {
        task: String,
        /// The step to start (default: the next one).
        role: Option<String>,
        /// Mark the task done (work the main chat did itself).
        #[arg(long, conflicts_with_all = ["role", "fail"])]
        done: bool,
        /// Mark the task failed, with why.
        #[arg(long, value_name = "REASON", conflicts_with = "role")]
        fail: Option<String>,
        /// Extra instructions for the step agent, or why with --done.
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// low, medium, high, xhigh or max (default: the agent settings').
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        tier: Option<String>,
    },
    /// Start the next attempt of a failed worker: a fresh lane like the
    /// failed one and a fresh agent told what failed (at most
    /// --max-attempts, else the agent settings' max_attempts, default 2).
    Retry {
        task: String,
        /// What failed, for the new agent (default: the recorded failure,
        /// the agent's last answer and its handoff note).
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// low, medium, high, xhigh or max for the new attempt.
        #[arg(long)]
        effort: Option<String>,
    },
    /// Land a task as one unit through a change set: its combined lane, or
    /// all its sub-task lanes together (all or nothing).
    Land {
        task: String,
        /// PR mode: don't open the pull request now.
        #[arg(long)]
        no_publish: bool,
    },
    /// Forget a task and its sub-tasks. Lanes and landings are kept.
    Rm {
        task: String,
        /// Also stop their running agents.
        #[arg(long)]
        stop: bool,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum OnOff {
    On,
    Off,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum LandViaArg {
    Push,
    Pr,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum AuthorityArg {
    Git,
    Local,
}

#[derive(Subcommand)]
enum AgentCommand {
    /// Create a lane for a task and start an agent on it in the background.
    /// Review and land its work like any lane when it's done.
    Start {
        /// Name for the new lane.
        lane: String,
        /// What the agent should do. Also the lane's intent (a long or multi-line
        /// task: its first sentence).
        #[arg(short, long, required_unless_present = "issue")]
        task: Option<String>,
        /// Work on this issue (`42`, `#42` or `L3`): the agent gets its title
        /// and body, and without --task its title is the lane's intent.
        #[arg(long, value_name = "ISSUE")]
        issue: Option<String>,
        /// The subscription: "claude" or "codex". Omitted: Pons picks among
        /// the allowed ones (the least busy; see `pons agent config show`).
        #[arg(long, visible_alias = "subscription")]
        agent: Option<String>,
        /// Model (one of the subscription's models; default: its default).
        #[arg(long)]
        model: Option<String>,
        /// Effort: low, medium, high, xhigh or max (default: the
        /// subscription's default).
        #[arg(long)]
        effort: Option<String>,
        /// A named preset from the agent settings (fills what's not given).
        #[arg(long)]
        preset: Option<String>,
        /// The role: orchestrator, coordinator or worker (default worker), or
        /// a step role recorded on the run for the lane's agent queue: coder,
        /// tester, reviewer or any other word (runs as a worker).
        #[arg(long)]
        role: Option<String>,
        /// Limit the agent's lane to paths matching this glob (repeatable).
        #[arg(long, value_name = "GLOB")]
        scope: Vec<String>,
        /// Make the scope a lock between lanes.
        #[arg(long, requires = "scope")]
        exclusive: bool,
        /// If an agent is running in the lane, queue this one to start when
        /// it (and its follow-ups) finish. The lane may already exist.
        #[arg(long)]
        queue: bool,
        /// The tier to run at (a name, recorded on the run).
        #[arg(long)]
        tier: Option<String>,
        /// If this step fails, start the next queued agent anyway (by
        /// default a failure pauses the lane's queue).
        #[arg(long)]
        continue_on_failure: bool,
        /// When agents run in a sandbox (Settings › Agents), start this one
        /// outside it. The owner's choice for one run: refused from a chat
        /// or an agent, and for queued agents.
        #[arg(long, conflicts_with = "queue")]
        without_sandbox: bool,
    },
    /// List the agents queued in a lane (next first). --resume restarts a
    /// queue paused by a failed step.
    Queue {
        lane: String,
        #[arg(long)]
        resume: bool,
    },
    /// Remove a queued agent from a lane's queue.
    Unqueue {
        lane: String,
        /// The queued agent's id (`q2` or `2`, from `pons agent queue`).
        id: String,
    },
    /// Agent settings: which subscriptions (claude, codex) agents may run on,
    /// for which roles, with which models, defaults and limits
    /// (~/.pons/agents.toml, per-repo override in .pons/agents.toml).
    #[command(subcommand)]
    Config(AgentConfigCommand),
    /// List agents started in this repo (or everywhere with --all).
    List {
        #[arg(long)]
        all: bool,
    },
    /// Show an agent's output so far.
    Log {
        lane: String,
        /// How much of the end of the output to show, in KB.
        #[arg(long, default_value_t = 64)]
        kb: usize,
    },
    /// Stop a running agent. Its lane and edits stay.
    Stop { lane: String },
    /// Send a lane agent a follow-up message (steer it, answer its question).
    /// It resumes the agent's session in its lane, now or after its current
    /// turn.
    Send {
        /// The agent's lane (or run id).
        lane: String,
        #[arg(default_value = "")]
        message: String,
        /// Follow the transcript until the turn answering this message ends.
        #[arg(long)]
        wait: bool,
        /// Attach a file (repeatable; at most 10 MB each). It's stored with
        /// the chat and its path given to the agent.
        #[arg(long = "attach", value_name = "PATH")]
        attach: Vec<PathBuf>,
        /// Claude model for this and later follow-ups.
        #[arg(long)]
        model: Option<String>,
        /// Effort for this and later follow-ups: low, medium, high, xhigh or max.
        #[arg(long)]
        effort: Option<String>,
        /// Who is sending, `kind:name` (default: $PONS_ACTOR, else you).
        #[arg(long)]
        actor: Option<String>,
    },
    /// Show a lane agent's chat: its first run and every follow-up turn.
    ChatLog {
        lane: String,
        /// Only entries after this `seq`.
        #[arg(long)]
        since: Option<u64>,
        /// How many entries to show without --since.
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Keep following new entries (Ctrl-C to stop).
        #[arg(long, short)]
        follow: bool,
    },
    /// Start queued follow-up turns as the agent finishes (started in the
    /// background by `pons agent send`).
    #[command(hide = true)]
    Worker { lane: String },
}

#[derive(Subcommand)]
enum AgentConfigCommand {
    /// The settings in effect and each subscription's state (installed,
    /// signed in, running agents, rate-limited).
    Show,
    /// Set one key, e.g. `subscriptions.codex.enabled false`,
    /// `subscriptions.claude.models opus,sonnet,haiku`, `orchestrator.model
    /// opus`, `presets.quick.effort low`, `soft_cap 8`. The owner's own
    /// (not from a chat or an agent): `approval_mode`, and `sandbox on`
    /// (agents run in a sandbox, macOS only).
    Set {
        key: String,
        value: String,
        /// Only this repo's override (.pons/agents.toml).
        #[arg(long)]
        here: bool,
    },
    /// Remove a key (back to the default); `presets.<name>` removes a preset.
    Unset {
        key: String,
        /// Only this repo's override (.pons/agents.toml).
        #[arg(long)]
        here: bool,
    },
}

#[derive(Subcommand)]
enum ExitCommand {
    /// Queue an exit for this repo.
    Queue,
    /// Cancel a queued exit that hasn't started, or dismiss one that ended.
    Cancel,
    /// Show the repo's queued exit.
    Status,
}

#[derive(Subcommand)]
enum GeneralCommand {
    /// Every registered repo's main chat (running, queue, approvals waiting
    /// for you, queued exit), its running agents and whether it's watched.
    Status,
    /// The general chat's watches.
    Watches,
    /// Watch repos: their notable events go to the general chat, which acts
    /// within your instructions and may message their chats. Ends with
    /// `pons general unwatch` or when the general chat's session ends.
    Watch {
        /// Registered repo names or paths.
        #[arg(required = true)]
        repos: Vec<String>,
        /// What the general chat should decide or do while watching.
        #[arg(long, short = 'm')]
        instructions: String,
    },
    /// Stop watching: some repos, one watch (--id), or --all.
    Unwatch {
        repos: Vec<String>,
        #[arg(long)]
        id: Option<u64>,
        #[arg(long)]
        all: bool,
    },
    /// Message a repo's main chat as the general chat would (its answer
    /// goes to the general chat).
    Send {
        /// A registered repo name or path.
        repo: String,
        message: String,
        /// Who is sending, `kind:name` (default: you).
        #[arg(long)]
        actor: Option<String>,
    },
}

#[derive(clap::Args)]
struct ChatArgs {
    /// Access earlier conversations and their outstanding work (MCP: @general).
    /// Use `pons chat threads` to start a new independent conversation.
    #[arg(long, global = true)]
    general: bool,
    #[command(subcommand)]
    command: ChatCommand,
}

#[derive(Subcommand)]
enum ChatTaskCommand {
    /// Stop one background command, by its task id (`pons chat status`) or
    /// the id of the tool call that started it. Claude Code stops it and the
    /// turn keeps going. Only you can: refused inside the chat and agents.
    Stop {
        /// The task id (or tool call id).
        id: String,
    },
}

#[derive(Subcommand)]
enum DecisionCommand {
    /// Answer a decision or ask for clarification without closing it. Owner only.
    Answer {
        /// The decision's id (`pons chat decisions`).
        id: u64,
        /// The option: its number or label.
        #[arg(required_unless_present_any = ["message", "clarify"], conflicts_with_all = ["message", "clarify"])]
        option: Option<String>,
        /// An explicit custom answer in your own words.
        #[arg(long, short, conflicts_with = "clarify")]
        message: Option<String>,
        /// Ask about the decision. No answer or work is submitted.
        #[arg(long, requires_all = ["request_id", "expected_rev"])]
        clarify: Option<String>,
        /// Unique ID to reuse when retrying this clarification.
        #[arg(long, requires = "clarify")]
        request_id: Option<String>,
        /// Decision revision seen on the card. Reject an outdated response.
        #[arg(long)]
        expected_rev: Option<u64>,
    },
    /// Close it without answering; nothing is sent. Only you can.
    Dismiss { id: u64 },
    /// Record a decision for the owner.
    Add {
        question: String,
        /// An option (2 to 4): `label` or `label=what it means`.
        #[arg(
            long = "option",
            short = 'o',
            value_name = "LABEL[=DESCRIPTION]",
            required = true
        )]
        options: Vec<String>,
        /// The recommended option's label.
        #[arg(long)]
        recommend: Option<String>,
        /// Why it's recommended.
        #[arg(long, requires = "recommend")]
        reason: Option<String>,
        /// What the owner needs to know to decide.
        #[arg(long)]
        context: Option<String>,
    },
    /// Take back decisions that no longer apply.
    Withdraw {
        #[arg(required = true)]
        ids: Vec<u64>,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Record that the owner answered it in the chat (sends nothing).
    Mark {
        id: u64,
        /// What they answered.
        answer: String,
        /// Their message (its `seq` in `pons chat log`; default: the latest).
        #[arg(long)]
        message: Option<u64>,
    },
}

#[derive(Subcommand)]
enum ChatCommand {
    /// Manage local conversations. Messages run through ponsd. Archiving leaves work running.
    Threads(mcp::ThreadArgs),
    /// Send the main chat a message. It runs now, or after the running turn.
    Send {
        #[arg(default_value = "")]
        message: String,
        /// Follow the transcript until the turn answering this message ends.
        #[arg(long)]
        wait: bool,
        /// Provider model for this and later turns (e.g. `sonnet`, `gpt-6-sol`).
        #[arg(long)]
        model: Option<String>,
        /// Claude or Codex for General and project chats. A switch settles
        /// the old session first. GPT starts in Ask mode.
        #[arg(long)]
        subscription: Option<String>,
        /// Effort for this and later turns: low, medium, high, xhigh or max
        /// (an empty value goes back to the agent settings' default).
        #[arg(long)]
        effort: Option<String>,
        /// Attach a file (repeatable; at most 10 MB each). Images go to
        /// the model as images, other files by path.
        #[arg(long = "attach", value_name = "PATH")]
        attach: Vec<PathBuf>,
        /// Who is sending, `kind:name` (default: you).
        #[arg(long)]
        actor: Option<String>,
    },
    /// Show the chat's transcript: the last entries, or those after --since.
    Log {
        /// Only entries after this `seq` (from a previous log or status).
        #[arg(long)]
        since: Option<u64>,
        /// How many entries to show without --since.
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Keep following new entries (Ctrl-C to stop).
        #[arg(long, short)]
        follow: bool,
    },
    /// Open the chat: create its current session if there isn't one and show
    /// it. Doesn't start the agent; the first message does (no cost).
    Open {
        /// How many of the session's last entries to show.
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
    /// Whether a turn is running, what's queued, the session, its context use
    /// and the estimated API-equivalent cost.
    Status,
    /// Stop the running turn. Queued messages run next unless --clear-queue.
    /// --background also stops the chat's background tasks (e.g. a dev
    /// server it started; listed by `pons chat status`).
    Stop {
        #[arg(long)]
        clear_queue: bool,
        #[arg(long)]
        background: bool,
    },
    /// Take back a queued message (by its id, from `chat send` or `chat
    /// status`) before any turn takes it in: the chat never sees it and it's
    /// hidden from the transcript. Refused once the running turn has it.
    Unsend {
        id: u64,
        /// Who is unsending, `kind:name` (default: you). An agent can only
        /// unsend its own messages.
        #[arg(long)]
        actor: Option<String>,
    },
    /// Read back a file sent with a message (#199), by the message's id and
    /// the attachment's place in it (from 0): an image as a small JPEG
    /// thumbnail, or the stored file with --full. --out writes the bytes to
    /// a file; --json returns them base64 in `data`.
    Attachment {
        /// The message's id (its `seq` in `pons chat log`).
        message: u64,
        /// Which attachment of the message, from 0.
        #[arg(default_value_t = 0)]
        index: usize,
        /// The stored file instead of a thumbnail (any file type).
        #[arg(long)]
        full: bool,
        /// The thumbnail's longest edge in pixels (default 320, at most 1600).
        #[arg(long, conflicts_with = "full")]
        max: Option<u32>,
        /// Write the bytes to this file.
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Start a new session without settling the old one (its transcript is
    /// archived). `pons chat end` settles lanes and writes a summary first.
    Reset,
    /// Which Pons events (agent finished, checks failed, lane ready, approval
    /// needed, landed, queue failed) wake the chat, and the failure alerts it
    /// gets as a watcher (#244). No flags: show them.
    Events {
        /// Turn events on for this repo's chat (the master switch).
        #[arg(long, conflicts_with = "off")]
        on: bool,
        /// Turn all events off for this repo's chat.
        #[arg(long)]
        off: bool,
        /// Switch a kind on (repeatable; `all` for every kind).
        #[arg(long, value_name = "KIND")]
        enable: Vec<String>,
        /// Switch a kind off (repeatable; `all` for every kind).
        #[arg(long, value_name = "KIND")]
        disable: Vec<String>,
        /// Failure alerts: a command failing inside a watched chat's running
        /// turn (the general chat's watched projects, this chat's agents).
        #[arg(long, value_name = "on|off", value_parser = parse_on_off)]
        failures: Option<bool>,
        /// At most one failure alert to this chat per this many seconds,
        /// whichever chat it watches failed (default 300); risky commands
        /// always alert.
        #[arg(long, value_name = "SECS")]
        failure_every: Option<u64>,
        /// Add a risky command pattern (repeatable): words in order, a
        /// trailing * for a prefix, e.g. "deploy*" or "terraform apply".
        #[arg(long, value_name = "PATTERN")]
        risky_add: Vec<String>,
        /// Take a risky command pattern out (repeatable).
        #[arg(long, value_name = "PATTERN")]
        risky_remove: Vec<String>,
    },
    /// End the session: a final turn lands what's ready, removes empty lanes,
    /// leaves handoff notes and writes a summary; then the transcript is
    /// archived and the next message starts a fresh session with a briefing.
    End {
        /// Follow the settle turn until the session is archived.
        #[arg(long)]
        wait: bool,
    },
    /// End your own chat session after this handoff turn finishes (chat only).
    HandoffEnd,
    /// List the chat's sessions (archived and current).
    Sessions,
    /// Show a session's transcript and summary.
    Show { id: u64 },
    /// Delete an archived session.
    Delete { id: u64 },
    /// Print the briefing a fresh session would start with now.
    Briefing,
    /// Approvals waiting for you: permission requests from the chat's turns
    /// and lane agents (a command, a web fetch, landing), and Pons's own
    /// (protected paths, secrets).
    Approvals {
        /// Also show recently answered, expired and cancelled ones.
        #[arg(long)]
        all: bool,
    },
    /// Answer an approval: the waiting run continues at once.
    Answer {
        /// The approval's id (`pons chat approvals`).
        id: u64,
        /// allow or deny.
        #[arg(value_parser = ["allow", "deny"])]
        answer: String,
        /// With allow: also allow this tool from now on (for the chat's
        /// session, or the agent's lane).
        #[arg(long)]
        always: bool,
        /// A note for the run (e.g. why it was denied).
        #[arg(long, short)]
        message: Option<String>,
    },
    /// Run a shell command yourself in the chat's directory, like `!` in the
    /// app (#147): the repo root, or the lane with --lane. It runs as you
    /// with your login shell's PATH; its output streams into the chat's
    /// transcript and goes with the agent's next turn. Follows the output
    /// until it exits (Ctrl-C leaves it running) unless --detach.
    Run {
        /// The command (quote it, or put it after the flags).
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
        /// Run it in this lane's agent chat (in the lane's directory).
        #[arg(long)]
        lane: Option<String>,
        /// Start it and return at once.
        #[arg(long)]
        detach: bool,
    },
    /// Stop a command `pons chat run` (or `!`) started: TERM, then KILL.
    RunStop {
        /// The command's id (printed when it starts; its entry's seq).
        id: u64,
        #[arg(long)]
        lane: Option<String>,
    },
    /// A command's output (up to the last 1 MB) and whether it's running.
    RunOutput {
        id: u64,
        #[arg(long)]
        lane: Option<String>,
    },
    /// Show or choose the chat's approval mode (#144), which also applies to
    /// the repo's lane agents: ask (anything the rules don't allow asks you),
    /// auto (Claude Code's auto mode: safe actions run, risky ones ask), full
    /// (nothing asks; use with care), or default (follow `approval_mode` in
    /// the agent settings). Landing protected paths and secrets always ask.
    /// Only you can change it: refused inside the chat and agents.
    Mode {
        #[arg(value_parser = ["ask", "auto", "full", "default"])]
        mode: Option<String>,
    },
    /// Answer a question the chat or an agent asked (AskUserQuestion): the
    /// waiting run continues with your answers. `--dismiss` declines it
    /// (the run hears you didn't answer).
    Reply {
        /// The question's id (`pons chat approvals`).
        id: u64,
        /// An answer as `<question>=<answer>`, where `<question>` is its
        /// number (1, 2, ...), header or full text, and `<answer>` an
        /// option's label, several labels joined with ", " for a
        /// pick-any question, or your own text. Repeat for each question.
        #[arg(long = "pick", short = 'p', value_name = "QUESTION=ANSWER")]
        picks: Vec<String>,
        /// Decline the question without answering.
        #[arg(long, conflicts_with = "picks")]
        dismiss: bool,
        /// A note for the run (with --dismiss).
        #[arg(long, short)]
        message: Option<String>,
    },
    /// Decisions the chat left for you (L116): questions you can answer when
    /// you like; nothing waits for them.
    Decisions {
        /// Also show the latest answered, dismissed and withdrawn ones.
        #[arg(long)]
        all: bool,
    },
    /// Answer a decision, dismiss it, or (for the chat) record one.
    #[command(subcommand)]
    Decision(DecisionCommand),
    /// The chat's running commands (background tasks, the turn's foreground
    /// call; listed by `pons chat status`).
    #[command(subcommand)]
    Task(ChatTaskCommand),
    /// Run queued turns until the queue is empty (started in the background
    /// by `pons chat send` when ponsd isn't running).
    #[command(hide = true)]
    Worker,
    /// Claude Code hooks for the chat's own process (internal).
    #[command(hide = true, subcommand)]
    Hook(ChatHookCommand),
}

#[derive(Subcommand)]
enum ChatHookCommand {
    /// PreToolUse hook for Bash (#247): reads the call on stdin and moves
    /// waits and long commands to the background, so the chat keeps taking
    /// messages. Prints nothing for other calls; never fails.
    Bash,
}

#[derive(Subcommand)]
enum PreviewCommand {
    /// Start a lane's dev server in the background on a free port (stable
    /// per lane) and wait until it answers. Prints the URL.
    Start {
        lane: String,
        /// Shell command to run instead of the configured one; use $PORT.
        #[arg(long = "cmd", value_name = "COMMAND")]
        command: Option<String>,
        /// Seconds to wait for the server to be ready (default 60).
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// List previews in this repo (or everywhere with --all).
    List {
        #[arg(long)]
        all: bool,
    },
    /// A lane's preview, and the command a preview there would run.
    Status { lane: String },
    /// Stop a lane's preview (its whole process group).
    Stop { lane: String },
    /// Show the end of a preview's output.
    Logs {
        lane: String,
        /// How much of the end of the output to show, in KB.
        #[arg(long, default_value_t = 64)]
        kb: usize,
    },
}

#[derive(Subcommand)]
enum AccountCommand {
    /// List git accounts and the default (never tokens).
    List,
    /// Which account this repo uses, and why (assigned, default or system).
    Show,
    /// Add or update an account. With a token (--token-stdin or --token-env;
    /// a classic or fine-grained GitHub token), login, name and email come
    /// from GitHub unless all are given. Without one, give an id, --name and
    /// --email (e.g. an SSH-only account with --ssh-key).
    Add {
        /// Account id (default: the GitHub login, lowercased).
        id: Option<String>,
        /// Commit author and committer name.
        #[arg(long)]
        name: Option<String>,
        /// Commit author and committer email.
        #[arg(long)]
        email: Option<String>,
        /// GitHub login.
        #[arg(long)]
        login: Option<String>,
        /// GitHub host (default github.com).
        #[arg(long)]
        host: Option<String>,
        /// Private key for SSH remotes.
        #[arg(long, value_name = "PATH")]
        ssh_key: Option<String>,
        #[arg(long)]
        label: Option<String>,
        /// Read the token from stdin (prompted without echo on a terminal).
        #[arg(long, conflicts_with = "token_env")]
        token_stdin: bool,
        /// Read the token from this environment variable.
        #[arg(long, value_name = "VAR")]
        token_env: Option<String>,
    },
    /// Copy a login the GitHub CLI already has (`gh auth token --user`).
    /// Without a user, gh's active login; with --list, show gh's logins.
    ImportGh {
        /// The gh login to import.
        user: Option<String>,
        /// Show the logins gh has instead of importing.
        #[arg(long)]
        list: bool,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        label: Option<String>,
    },
    /// Sign in with GitHub's device flow: enter the code shown at the URL
    /// shown. Needs a GitHub OAuth app's client id (--client-id, saved with
    /// --save-client-id, or $PONS_GITHUB_CLIENT_ID).
    Login {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        client_id: Option<String>,
        /// Remember --client-id in ~/.pons/accounts.toml.
        #[arg(long, requires = "client_id")]
        save_client_id: bool,
    },
    /// Remove an account and its token from the keychain.
    Rm { id: String },
    /// Show or set the default account (used by repos with none assigned).
    Default {
        id: Option<String>,
        /// No default: unassigned repos use the global git setup.
        #[arg(long, conflicts_with = "id")]
        clear: bool,
    },
    /// Assign an account to this repo (`system`: the global git and gh
    /// setup). --clear goes back to the default account.
    Use {
        account: Option<String>,
        #[arg(long, conflicts_with = "account")]
        clear: bool,
    },
}

#[derive(Subcommand)]
enum SecretCommand {
    /// Store a secret in the keychain. The value comes from stdin (prompted
    /// without echo on a terminal) or --from-env, never from an argument.
    /// Setting an existing secret replaces its value (a rotation).
    Set {
        name: String,
        /// Available in this repo (default for a new secret: the repo you're in).
        #[arg(long, value_name = "PATH", conflicts_with = "global")]
        repo: Option<PathBuf>,
        /// Available in every repo.
        #[arg(long)]
        global: bool,
        /// Read the value from this environment variable.
        #[arg(long, value_name = "VAR")]
        from_env: Option<String>,
        #[arg(long, short)]
        description: Option<String>,
    },
    /// List secrets: names, scope, grants, versions, and runs holding an
    /// outdated value. Never values.
    List,
    /// Delete a secret from the keychain and Pons (scrubbing it from agent logs first).
    Rm { name: String },
    /// Let an agent or lane get a secret injected: agent:claude, agent:codex,
    /// agent:claude@<model>, lane:<name> or all-agents. People only.
    Grant {
        name: String,
        #[arg(long, value_name = "SELECTOR")]
        to: String,
    },
    /// Take a grant away. Runs started from now on don't get the secret.
    Revoke {
        name: String,
        #[arg(long, alias = "to", value_name = "SELECTOR")]
        from: String,
    },
    /// Replace a secret's value (stdin or --from-env). Running agents that
    /// got the old one show as stale in `pons secret list`.
    Rotate {
        name: String,
        #[arg(long, value_name = "VAR")]
        from_env: Option<String>,
    },
    /// Move a .env file's values into the keychain. With --replace, the
    /// file's values become `pons-secret:<NAME>` references; without it the
    /// file is left as it is.
    ImportEnv {
        path: PathBuf,
        #[arg(long, value_name = "PATH", conflicts_with = "global")]
        repo: Option<PathBuf>,
        #[arg(long)]
        global: bool,
        #[arg(long)]
        replace: bool,
    },
    /// Run a command with your secrets as environment variables: every secret
    /// in scope for a person, only granted ones when $PONS_ACTOR is an agent.
    /// With --json, output is captured and injected values are redacted.
    /// --secret NAME adds a secret the owner saved from this chat's request
    /// card (by name; it must have been saved for this chat, lane or
    /// project); then the output is always captured and redacted.
    Run {
        /// Match `lane:` grants for this lane (default: the lane you're in).
        #[arg(long)]
        lane: Option<String>,
        /// A secret saved from a request card, by name. Repeatable.
        #[arg(long = "secret", value_name = "NAME")]
        secrets: Vec<String>,
        /// With captured output: stop the command after this many seconds
        /// (default 600).
        #[arg(long, value_name = "SECS")]
        timeout: Option<u64>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Ask the owner for a secret (for agents): a card shows in your chat
    /// with a masked field. The value goes into the keychain, never into the
    /// chat; use it afterwards with `pons secret run --secret NAME -- …`.
    Ask {
        /// The environment variable name, e.g. STRIPE_TEST_KEY.
        name: String,
        /// Why it's needed: the owner reads it on the card.
        #[arg(long)]
        reason: String,
        /// Who may use it: chat, lane (a lane agent's) or project. The owner
        /// chooses in the end.
        #[arg(long)]
        scope: Option<String>,
        /// Ask in this lane's agent chat (default: the chat you run in).
        #[arg(long)]
        lane: Option<String>,
    },
    /// Secret requests and the secrets saved from them: names, reasons and
    /// status, never values. This chat's, or with --all the repo's.
    Requests {
        #[arg(long)]
        lane: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Save the secret request ID asks for (the owner's). The value comes
    /// from stdin (prompted without echo on a terminal) or --from-env, and
    /// goes only into the keychain.
    Fill {
        id: u64,
        /// Who may use it: chat, lane or project (default: what was asked).
        #[arg(long)]
        scope: Option<String>,
        /// How long it lasts: once, 1h, 24h (default) or until-deleted.
        #[arg(long, value_name = "WHEN")]
        expires: Option<String>,
        /// Read the value from this environment variable.
        #[arg(long, value_name = "VAR")]
        from_env: Option<String>,
    },
    /// Turn secret request ID down (the owner's).
    Decline { id: u64 },
    /// Delete the secret saved from request ID (the owner's): no command gets
    /// it any more and it leaves the keychain.
    Delete { id: u64 },
}

#[derive(Subcommand)]
enum ConnectorCommand {
    /// List the servers both CLIs have: client, scope, transport, address
    /// and status. Never tokens, headers or env values.
    List {
        /// Check every server's status now (`claude mcp list`, `codex mcp
        /// list`; a few seconds).
        #[arg(long)]
        refresh: bool,
    },
    /// Add an HTTP MCP server by URL to your user config (both CLIs, or
    /// --client). Yours only: refused inside chats and agents, which ask
    /// with pons_connector_add.
    Add {
        /// Letters, digits, '_' and '-'.
        name: String,
        /// The server's https:// address.
        url: String,
        /// claude or codex (repeat for both; default: every installed one).
        #[arg(long = "client")]
        clients: Vec<String>,
    },
    /// Remove a server from the CLIs' config (user or local scope). Yours
    /// only, like add.
    Rm {
        name: String,
        /// claude or codex (default: every CLI that has it).
        #[arg(long)]
        client: Option<String>,
        /// user or local, when a CLI has the name in more than one.
        #[arg(long)]
        scope: Option<String>,
        /// For a Claude Code server of one project (local scope).
        #[arg(long)]
        project: Option<String>,
    },
    /// Sign in to a server in your browser: ponsd runs the CLI's own `mcp
    /// login`. People only.
    SignIn {
        name: String,
        /// claude or codex (default: every CLI that has it, one after the
        /// other).
        #[arg(long)]
        client: Option<String>,
        /// user, local, project or other, when a CLI has the name in more
        /// than one (`pons connector list` shows each).
        #[arg(long)]
        scope: Option<String>,
        /// The project of a local or project server.
        #[arg(long)]
        project: Option<String>,
        /// Answer this chat card (a request from pons_connector_signin).
        #[arg(long)]
        request: Option<u64>,
        /// Start it and return: follow it with `pons connector list`.
        #[arg(long)]
        no_wait: bool,
    },
    /// Stop a sign-in that's waiting for the browser.
    Cancel {
        name: String,
        #[arg(long)]
        client: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        project: Option<String>,
    },
    /// Sign out of a server: the CLI deletes its stored sign-in. People
    /// only.
    SignOut {
        name: String,
        #[arg(long)]
        client: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        project: Option<String>,
    },
    /// Ask the owner to sign in (what a chat or agent does): a card in the
    /// chat; nothing starts until the owner clicks Sign in.
    Ask {
        name: String,
        /// Why it's needed, in one line: the owner reads it on the card.
        #[arg(long)]
        reason: String,
        #[arg(long = "client")]
        clients: Vec<String>,
        /// Ask in this lane's agent chat.
        #[arg(long)]
        lane: Option<String>,
    },
    /// Dismiss a sign-in card (the owner's).
    Decline { id: u64 },
}

#[derive(Subcommand)]
enum McpConnectionCommand {
    /// List connections: name, URL, how they sign in, which repos may use
    /// them and whether they're ready. Never tokens.
    List,
    /// Add a remote MCP server. No repo may use it until you grant one.
    Add {
        /// Its name: lowercase letters, digits and '-'. Sessions see its
        /// tools through Pons's own server as `<name>__<tool>`.
        name: String,
        /// The server's https:// address.
        url: String,
        /// How it signs in: secret:<NAME> (a bearer token kept as the Pons
        /// secret NAME) or oauth (sign in in the browser with
        /// `pons mcp-connection sign-in NAME`).
        #[arg(long)]
        auth: String,
        /// Only http (Streamable HTTP) for now.
        #[arg(long)]
        transport: Option<String>,
    },
    /// Remove a connection. Its tools stop working at once; an OAuth
    /// connection's tokens are revoked (where the server offers that) and
    /// deleted.
    Rm { name: String },
    /// Sign in to an OAuth connection in your browser. ponsd does it and
    /// keeps the tokens in the keychain, refreshing them as needed. People
    /// only.
    SignIn {
        name: String,
        /// Print the address instead of opening the browser.
        #[arg(long)]
        no_browser: bool,
        /// Start the sign-in and return: follow it with
        /// `pons mcp-connection status NAME`.
        #[arg(long)]
        no_wait: bool,
    },
    /// A connection's status: connected, expired (sign in again) or never
    /// signed in, and a sign-in under way.
    Status {
        name: String,
        /// Also ask its server (through ponsd) whether it answers and how
        /// many tools it offers.
        #[arg(long)]
        check: bool,
    },
    /// Let a repo's chats and agents use a connection (default: the repo
    /// you're in). People only.
    Grant {
        name: String,
        #[arg(long, value_name = "PATH", conflicts_with = "all")]
        repo: Option<PathBuf>,
        /// Every repo's chats and agents.
        #[arg(long)]
        all: bool,
    },
    /// Take a repo's access away (default: the repo you're in). People only.
    Revoke {
        name: String,
        #[arg(long, value_name = "PATH", conflicts_with = "all")]
        repo: Option<PathBuf>,
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand)]
enum AssetsCommand {
    /// The inventory (same as plain `pons assets`).
    List,
    /// Change what this repo inherits from the library (.pons/assets.toml,
    /// untracked). Prints the resulting config.
    Inherit {
        /// References to inherit, e.g. profile:rust mcp:github skill:deploy.
        refs: Vec<String>,
        /// Stop inheriting a reference. Repeatable.
        #[arg(long, value_name = "REF")]
        remove: Vec<String>,
        /// Leave out an inherited asset (even one that comes from a profile). Repeatable.
        #[arg(long, value_name = "REF")]
        disable: Vec<String>,
        /// Undo --disable. Repeatable.
        #[arg(long, value_name = "REF")]
        enable: Vec<String>,
    },
    /// Write the inherited assets into this repo: .mcp.json (Claude Code),
    /// .codex/config.toml (Codex), .claude/skills, .agents/skills,
    /// .claude/agents, and rules between markers in AGENTS.md. Idempotent;
    /// never writes secret values (references become ${NAME}).
    Apply {
        /// Which agent's files: claude, codex or all (default: the repo's
        /// `tools`, else what the last apply used, else all).
        #[arg(long)]
        tool: Option<String>,
        /// Show what would change, with a diff, without writing.
        #[arg(long)]
        dry_run: bool,
        /// Replace your own same-named MCP servers, skills and agents.
        #[arg(long)]
        force: bool,
        /// Inherit these references first (one command to set up a repo). Repeatable.
        #[arg(long, value_name = "REF")]
        inherit: Vec<String>,
    },
    /// Registered repos whose materialized files differ from what their
    /// inheritance says (edited by hand, or the library changed).
    Drift,
}

#[derive(Subcommand)]
enum LibraryCommand {
    /// List the library.
    List {
        /// Only this kind: mcp, skill, agent, rule or profile.
        #[arg(long)]
        kind: Option<String>,
    },
    /// Import an asset from a file or an existing repo.
    ///
    /// mcp: from a .mcp.json, ~/.claude.json or Codex config.toml (or a repo
    /// holding one); ${VAR} becomes a secret reference, and secret-looking
    /// literals are replaced by one. skill: a skill directory or a repo.
    /// agent: a .md file or a repo (.claude/agents). rule: a markdown file
    /// or a repo's AGENTS.md, whole or one --entry section.
    Add {
        /// mcp, skill, agent or rule.
        kind: String,
        /// Name in the library.
        name: String,
        /// File or directory to import from.
        #[arg(long)]
        from: PathBuf,
        /// What to take from the source when it differs from the name: the
        /// MCP server, skill or agent name, or a rule's section heading.
        #[arg(long)]
        entry: Option<String>,
        /// Replace an existing library asset.
        #[arg(long)]
        force: bool,
    },
    /// Show an asset (kind:name), with its content.
    Show { reference: String },
    /// Remove an asset (kind:name) from the library.
    Rm { reference: String },
    /// Profiles: named sets of assets, e.g. rust or web.
    #[command(subcommand)]
    Profile(ProfileCommand),
}

#[derive(Subcommand)]
enum ProfileCommand {
    /// Make a profile.
    New {
        name: String,
        /// Assets (kind:name, including profile:other) it includes.
        #[arg(long = "include", short = 'i', value_name = "REF")]
        include: Vec<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
        /// Replace an existing profile.
        #[arg(long)]
        force: bool,
    },
    /// Change a profile.
    Edit {
        name: String,
        #[arg(long, value_name = "REF")]
        add: Vec<String>,
        #[arg(long, value_name = "REF")]
        remove: Vec<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
    },
    /// List profiles with what they expand to.
    List,
}

#[derive(Subcommand)]
enum ReposCommand {
    /// List registered repos.
    List,
    /// Register an existing Pons repo (default: the one you're in).
    Add {
        path: Option<PathBuf>,
        #[arg(long)]
        name: Option<String>,
    },
    /// Forget a repo. Its files are untouched.
    Rm { path: PathBuf },
}

#[derive(Subcommand)]
enum CliCommand {
    /// Which `pons` is on your login shell's PATH, whose it is, and where
    /// Install would link it.
    Status,
    /// Link the `pons` inside Pons.app onto your PATH: into a writable
    /// directory already on it (/usr/local/bin, /opt/homebrew/bin), else
    /// ~/.local/bin plus one marked line in your shell's login profile.
    /// Run it with the pons inside Pons.app.
    Install {
        /// Replace an existing link to a pons that isn't from Pons.app.
        #[arg(long)]
        replace: bool,
    },
    /// Remove the `pons` links into Pons.app and the PATH line Install added.
    Uninstall,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Install and start ponsd as a background service (launchd or systemd).
    Install {
        /// The ponsd binary the service runs (default: the one next to this
        /// pons, else on PATH). The Pons app passes the one in its bundle.
        #[arg(long, value_name = "PATH")]
        ponsd: Option<PathBuf>,
    },
    /// Stop ponsd and remove the background service.
    Uninstall,
    /// Restart the background service, e.g. after its binary was updated.
    Restart,
    /// Show whether ponsd is running and which repos it serves.
    Status,
    /// Serve remote clients over authenticated HTTP (saved in ~/.pons/remote.toml;
    /// restarts the background service if installed). Default address 127.0.0.1:7878.
    ServeRemote {
        /// Address to listen on. Keep it on localhost and put Cloudflare Tunnel in front.
        #[arg(long, value_name = "ADDR")]
        listen: Option<String>,
        /// Serve on this machine's Tailscale address (waiting for Tailscale to come
        /// up) and accept only tailnet peers. Device tokens are still required.
        #[arg(long, conflicts_with = "listen")]
        tailscale: bool,
        /// Port for --tailscale (default 7878).
        #[arg(long, value_name = "PORT", requires = "tailscale")]
        port: Option<u16>,
        /// Turn remote access off.
        #[arg(long, conflicts_with_all = ["listen", "tailscale"])]
        off: bool,
        /// Require Cloudflare Access: your team domain, e.g. myteam.cloudflareaccess.com.
        #[arg(long, value_name = "DOMAIN", requires = "cf_aud")]
        cf_team_domain: Option<String>,
        /// The Access application's audience (AUD) tag.
        #[arg(long, value_name = "AUD", requires = "cf_team_domain")]
        cf_aud: Option<String>,
        /// Stop requiring Cloudflare Access.
        #[arg(long, conflicts_with = "cf_team_domain")]
        no_cf_access: bool,
    },
}

fn main() {
    pons_platform::with_main_stack(run_main)
}

fn run_main() {
    let cli = Cli::parse();
    #[cfg(windows)]
    if let Command::Supervise {
        exit,
        stdin,
        shell,
        run,
    } = &cli.command
    {
        let code = pons_platform::process::supervise(exit, stdin.as_deref(), shell.as_deref(), run);
        std::process::exit(code);
    }
    // Runs before every Bash call in a chat: no runtime, nothing that can
    // fail (a hook's error could block the call).
    if let Command::Chat(ChatArgs {
        command: ChatCommand::Hook(ChatHookCommand::Bash),
        ..
    }) = &cli.command
    {
        pons_api::chat::bash_hook::run_stdio();
        return;
    }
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
        #[cfg(windows)]
        Command::Supervise { .. } => unreachable!("run_main runs it"),
        Command::Door {
            socket,
            vars,
            sandbox,
            no_sandbox: _,
            run,
        } => {
            let vars = vars
                .iter()
                .map(|var| match var.split_once('=') {
                    Some((key, value)) => Ok((key.to_owned(), value.to_owned())),
                    None => Err(anyhow!("--var takes KEY=VALUE, not {var}")),
                })
                .collect::<Result<_>>()?;
            let sandbox = sandbox
                .map(|json| serde_json::from_str(&json).context("reading the run's sandbox"))
                .transpose()?;
            let code = pons_api::door::hold(&socket, vars, sandbox, &run).await;
            std::process::exit(code.map_err(anyhow::Error::msg)?)
        }
        Command::Init { path, lanes_dir } => {
            let path = path.map(|p| cwd.join(p)).unwrap_or(cwd);
            let lanes_dir = lanes_dir.map(|d| d.to_string_lossy().into_owned());
            let info: serde_json::Value = call(&path, Request::Init { lanes_dir }).await?;
            out.print(&info, || {
                format!(
                    "Initialized Pons in {}\n  trunk: {}\n  lanes: {}",
                    info["root"].as_str().unwrap_or(""),
                    info["trunk"].as_str().unwrap_or(""),
                    info["lanes_dir"].as_str().unwrap_or("")
                )
            })
        }
        Command::Clone { url, dest } => {
            let dest = match dest {
                Some(d) => cwd.join(d),
                None => cwd.join(pons_api::clone_dir_name(&url).ok_or_else(|| {
                    anyhow!("can't tell a folder name from {url}; pass a destination")
                })?),
            };
            let info = pons_api::repo_clone(&url, &dest)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&info, || {
                format!(
                    "Cloned {url} into {}\n  trunk: {}",
                    info["root"].as_str().unwrap_or(""),
                    info["trunk"].as_str().unwrap_or("")
                )
            })
        }
        Command::Create { path } => {
            let path = cwd.join(path);
            let info = pons_api::repo_create(&path).await.map_err(|e| anyhow!(e))?;
            out.print(&info, || {
                format!(
                    "Created {}\n  trunk: {}",
                    info["root"].as_str().unwrap_or(""),
                    info["trunk"].as_str().unwrap_or("")
                )
            })
        }
        Command::Lane(LaneCommand::New {
            name,
            intent,
            issue,
            actor,
            thread,
            scope,
            exclusive,
        }) => {
            let actor = actor_or_user(actor)?;
            let view: LaneView = call(
                &cwd,
                Request::LaneNew {
                    name,
                    intent: intent.unwrap_or_default(),
                    actor,
                    thread: thread.or_else(pons_core::thread_from_env),
                    scope,
                    exclusive,
                    issue,
                },
            )
            .await?;
            out.print(&view, || {
                let mut text = format!(
                    "Created lane {} at {}\n  cd {}",
                    view.lane.name, view.lane.path, view.lane.path
                );
                if let Some(issue) = &view.issue {
                    text.push_str(&format!("\n  issue: {}", render_issue_ref(issue)));
                }
                if let Some(scope) = &view.scope {
                    text.push_str(&format!("\n  scope: {}", render_scope(scope)));
                }
                if let Some(warning) = view.frozen_warning() {
                    text.push_str(&format!("\n\nwarning: {warning}"));
                }
                text
            })
        }
        Command::Lane(LaneCommand::Scope {
            name,
            set,
            clear,
            exclusive,
            shared,
        }) => {
            let exclusive = match (exclusive, shared) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            let view: LaneView = call(
                &cwd,
                Request::LaneScope {
                    lane: name,
                    set,
                    clear,
                    exclusive,
                },
            )
            .await?;
            out.print(&view, || match &view.scope {
                Some(scope) => format!("Lane {} scope: {}", view.lane.name, render_scope(scope)),
                None => format!(
                    "Lane {} has no scope (it may change anything)",
                    view.lane.name
                ),
            })
        }
        Command::Approve { lane, actor } => {
            let lane = resolve_lane(&cwd, lane)?;
            let actor = approver(actor)?;
            let approval: pons_core::scope::Approval = call(
                &cwd,
                Request::Approve {
                    lane,
                    actor,
                    version: None,
                },
            )
            .await?;
            out.print(&approval, || {
                let mut text = format!(
                    "Approved lane {} at {} as {}",
                    approval.lane,
                    short(&approval.commit_id),
                    approval.actor
                );
                if approval.files.is_empty() {
                    text.push_str("\n  (it touches no protected paths right now)");
                } else {
                    text.push_str(&format!("\n  protected: {}", approval.files.join(", ")));
                }
                text.push_str("\n  any further edit needs a new approval");
                text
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
        Command::Lane(LaneCommand::Rm { name, if_finished }) => {
            // `--if-finished` is its own request, so an older ponsd refuses
            // it rather than ignoring the guard and removing anyway.
            let request = if if_finished {
                Request::LaneRemoveFinished { lane: name.clone() }
            } else {
                Request::LaneRemove { lane: name.clone() }
            };
            let _: serde_json::Value = call(&cwd, request).await?;
            out.print(&serde_json::json!({ "removed": name }), || {
                format!("Removed lane {name}")
            })
        }
        Command::Lane(LaneCommand::Clean {
            name,
            finished,
            dry_run,
        }) => {
            let report: pons_api::LaneCleanReport = call(
                &cwd,
                Request::LaneClean {
                    lane: name,
                    finished,
                    dry_run,
                },
            )
            .await?;
            out.print(&report, || render_lane_clean(&report))
        }
        Command::Lane(LaneCommand::Cost { name }) => {
            let report: pons_api::lane_cost::LaneCostReport =
                call(&cwd, Request::LaneCost { lane: name }).await?;
            out.print(&report, || render_lane_cost(&report))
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
                let text = match (outcome.moved, outcome.has_conflict) {
                    (false, _) => {
                        format!("{} is already on the latest trunk ({tip})", outcome.target)
                    }
                    (true, false) => format!("Moved {} onto trunk {tip}", outcome.target),
                    (true, true) => format!(
                        "Moved {} onto trunk {tip}, with conflicts to resolve (see `pons conflicts`, or `pons conflicts --fix` for an agent)",
                        outcome.target
                    ),
                };
                if outcome.union_merged.is_empty() {
                    text
                } else {
                    format!(
                        "{text}\n  kept both sides in add-only files: {}",
                        outcome.union_merged.join(", ")
                    )
                }
            })
        }
        Command::Land {
            lane,
            test: false,
            allow_secret,
            drop_frozen_edits,
            fix,
            agent,
            model,
        } => {
            let lane = resolve_lane(&cwd, lane)?;
            let options = pons_api::FixOptions { agent, model };
            let run = waiving_run(&cwd, &allow_secret)?;
            let landed = pons_api::chat::approvals::land_with_approvals(
                run.as_ref(),
                &cwd,
                &lane,
                allow_secret,
                drop_frozen_edits,
                |waivers| {
                    let (cwd, lane, options) = (&cwd, &lane, &options);
                    async move {
                        pons_api::land_fixing(cwd, lane, &waivers, fix.then_some(options)).await
                    }
                },
            )
            .await
            .map_err(|e| anyhow!(e))?;
            let landed: LandOutcome = serde_json::from_value(landed)?;
            out.print(&landed, || render_landed(&landed))?;
            report_landed_issue(&cwd, &landed).await;
            Ok(())
        }
        Command::Land {
            lane,
            test: true,
            allow_secret,
            drop_frozen_edits,
            fix,
            agent,
            model,
        } => {
            let lane = resolve_lane(&cwd, lane)?;
            let options = pons_api::FixOptions { agent, model };
            let run = waiving_run(&cwd, &allow_secret)?;
            let outcome: TestedLanding = pons_api::chat::approvals::land_with_approvals(
                run.as_ref(),
                &cwd,
                &lane,
                allow_secret,
                drop_frozen_edits,
                |waivers| {
                    let (cwd, lane, options) = (&cwd, &lane, &options);
                    async move {
                        pons_api::land_tested_with(cwd, lane, &waivers, fix.then_some(options))
                            .await
                    }
                },
            )
            .await
            .map_err(|e| anyhow!(e))?;
            out.print(&outcome, || {
                let mut text = render_test(&outcome.test);
                match &outcome.land {
                    Some(landed) => text.push_str(&format!("\n\n{}", render_landed(landed))),
                    None => text.push_str("\n\nNot landed: fix the failing checks and try again."),
                }
                text.push_str(&render_fix(&outcome.fix));
                text
            })?;
            if let Some(landed) = &outcome.land {
                report_landed_issue(&cwd, landed).await;
            }
            if outcome.land.is_none() {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Why {
            target,
            lane,
            trunk,
        } => {
            let (file, line) = split_line(&target);
            let here = locate(&cwd)?;
            let lane = if trunk {
                None
            } else {
                lane.or(here.lane.clone())
            };
            let path = repo_relative(&here, &cwd, file)?;
            let why: pons_api::WhyRuns = call(&cwd, Request::Why { path, line, lane }).await?;
            out.print(&why, || render_why(&why, line.is_some()))
        }
        Command::Review { lane, stat } => {
            let lane = resolve_lane(&cwd, lane)?;
            let review: pons_api::ReviewRuns = call(&cwd, Request::Review { lane }).await?;
            out.print(&review, || render_review(&review, !stat))
        }
        Command::Overlaps { lane } => {
            let lane = lane.or_else(|| current_lane(&cwd));
            let overlaps: Vec<pons_engine::LaneOverlap> =
                call(&cwd, Request::Overlaps { lane }).await?;
            out.print(&overlaps, || render_overlaps(&overlaps))
        }
        Command::Conflicts {
            lane,
            fix,
            agent,
            model,
        } => {
            let lane = resolve_lane(&cwd, lane)?;
            let options = pons_api::FixOptions { agent, model };
            let report = pons_api::conflicts(&cwd, &lane, fix.then_some(&options))
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&report, || {
                let mut text = render_conflicts(&report.context);
                text.push_str(&render_fix(&report.fix));
                text
            })
        }
        Command::Test {
            lane, fix: false, ..
        } => {
            let lane = resolve_lane(&cwd, lane)?;
            // A device run's log streams to stderr as it arrives.
            let sink: pons_api::devices::LogSink = std::sync::Arc::new(|text: &str| {
                use std::io::Write as _;
                let mut err = std::io::stderr();
                let _ = err.write_all(text.as_bytes());
                let _ = err.flush();
            });
            let outcome = pons_api::test_with_log(&cwd, &lane, Some(sink))
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&outcome, || render_test(&outcome))?;
            if !outcome.passed {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Test {
            lane,
            fix: true,
            agent,
            model,
        } => {
            let lane = resolve_lane(&cwd, lane)?;
            let options = pons_api::FixOptions { agent, model };
            let outcome = pons_api::test_fix(&cwd, &lane, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&outcome, || {
                format!("{}{}", render_test(&outcome.test), render_fix(&outcome.fix))
            })?;
            if !outcome.test.passed {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Cost { lane, since } => {
            let report: pons_api::CostReport = call(
                &cwd,
                Request::Cost {
                    lane,
                    since_days: since,
                },
            )
            .await?;
            out.print(&report, || render_cost(&report))
        }
        Command::Ask {
            question,
            lane,
            agent,
            model,
            context_only,
        } => {
            let options = pons_api::AskOptions {
                lane: lane.or_else(|| current_lane(&cwd)),
                agent,
                model,
                context_only,
            };
            let outcome = pons_api::ask(&cwd, &question, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&outcome, || render_ask(&outcome))
        }
        Command::Log { limit } => {
            let landings: Vec<pons_api::LandingRuns> = call(&cwd, Request::Log { limit }).await?;
            out.print(&landings, || render_log(&landings))
        }
        Command::Files { lane, trunk } => {
            let lane = if trunk {
                None
            } else {
                lane.or_else(|| current_lane(&cwd))
            };
            let list: pons_engine::FileList = call(&cwd, Request::Files { lane }).await?;
            out.print(&list, || list.files.join("\n"))
        }
        Command::Repos(ReposCommand::List) => {
            let repos = pons_api::repos().map_err(|e| anyhow!(e))?;
            out.print(&repos, || {
                if repos.is_empty() {
                    return "No repos registered. `pons init` or `pons repos add` registers one."
                        .to_owned();
                }
                repos
                    .iter()
                    .map(|r| {
                        let tag = match &r.remote {
                            Some(remote) => format!("(remote: {remote})"),
                            None => "(local)".to_owned(),
                        };
                        format!("{:<20} {:<16} {}", r.entry.name, tag, r.entry.path)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        Command::Repos(ReposCommand::Add { path, name }) => {
            let path = path.map(|p| cwd.join(p)).unwrap_or(cwd);
            let entry = pons_api::repo_add(&path, name.as_deref()).map_err(|e| anyhow!(e))?;
            out.print(&entry, || {
                format!("Registered {} ({})", entry.name, entry.path)
            })
        }
        Command::Repos(ReposCommand::Rm { path }) => {
            let path = cwd.join(path);
            let removed = pons_api::repo_remove(&path).map_err(|e| anyhow!(e))?;
            out.print(&serde_json::json!({ "removed": removed }), || {
                if removed {
                    "Forgot repo".to_owned()
                } else {
                    "That repo wasn't registered".to_owned()
                }
            })
        }
        Command::Assets {
            command: None | Some(AssetsCommand::List),
        } => {
            let assets = pons_api::assets().map_err(|e| anyhow!(e))?;
            out.print(&assets, || render_assets(&assets))
        }
        Command::Assets {
            command:
                Some(AssetsCommand::Inherit {
                    refs,
                    remove,
                    disable,
                    enable,
                }),
        } => {
            let cfg = pons_api::assets_inherit(&cwd, &refs, &remove, &disable, &enable)
                .map_err(|e| anyhow!(e))?;
            out.print(&cfg, || {
                let mut text = format!("inherit: {}\n", cfg.inherit.join(", "));
                for (r, o) in &cfg.overrides {
                    if o.disabled {
                        text.push_str(&format!("disabled: {r}\n"));
                    } else {
                        text.push_str(&format!("override: {r}\n"));
                    }
                }
                text.push_str("Run `pons assets apply` to write the files.");
                text
            })
        }
        Command::Assets {
            command:
                Some(AssetsCommand::Apply {
                    tool,
                    dry_run,
                    force,
                    inherit,
                }),
        } => {
            let outcome = pons_api::assets_apply(
                &cwd,
                &pons_api::AssetsApplyOptions {
                    tool,
                    dry_run,
                    force,
                    inherit,
                },
            )
            .map_err(|e| anyhow!(e))?;
            out.print(&outcome, || render_apply(&outcome))
        }
        Command::Assets {
            command: Some(AssetsCommand::Drift),
        } => {
            let reports = pons_api::assets_drift().map_err(|e| anyhow!(e))?;
            out.print(&reports, || render_drift(&reports))
        }
        Command::Library(LibraryCommand::List { kind }) => {
            let entries = pons_api::library_list(kind.as_deref()).map_err(|e| anyhow!(e))?;
            out.print(&entries, || {
                if entries.is_empty() {
                    return "The library is empty. Import with `pons library add <kind> <name> --from <path>`."
                        .to_owned();
                }
                entries
                    .iter()
                    .map(|e| format!("{:<28} {}", e.reference, first_line(&e.description)))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        Command::Library(LibraryCommand::Add {
            kind,
            name,
            from,
            entry,
            force,
        }) => {
            let from = cwd.join(from);
            let added = pons_api::library_add(&kind, &name, &from, entry.as_deref(), force)
                .map_err(|e| anyhow!(e))?;
            out.print(&added, || {
                let mut text = format!("Added {} ({})", added.entry.reference, added.entry.path);
                for n in &added.notes {
                    text.push_str(&format!("\n  {n}"));
                }
                if !added.secret_refs.is_empty() {
                    text.push_str(&format!(
                        "\nSecrets it references: {} (store each with `pons secret set NAME`)",
                        added.secret_refs.join(", ")
                    ));
                }
                text
            })
        }
        Command::Library(LibraryCommand::Show { reference }) => {
            let shown = pons_api::library_show(&reference).map_err(|e| anyhow!(e))?;
            out.print(&shown, || {
                let mut text = format!("{}  {}\n", shown.entry.reference, shown.entry.path);
                if !shown.files.is_empty() {
                    text.push_str(&format!("files: {}\n", shown.files.join(", ")));
                }
                if !shown.secret_refs.is_empty() {
                    text.push_str(&format!("secrets: {}\n", shown.secret_refs.join(", ")));
                }
                if !shown.resolved.is_empty() {
                    text.push_str(&format!("expands to: {}\n", shown.resolved.join(", ")));
                }
                text.push('\n');
                text.push_str(shown.content.trim_end());
                text
            })
        }
        Command::Library(LibraryCommand::Rm { reference }) => {
            let removed = pons_api::library_remove(&reference).map_err(|e| anyhow!(e))?;
            out.print(&removed, || {
                let mut text = if removed.removed {
                    format!("Removed {reference}")
                } else {
                    format!("{reference} wasn't in the library")
                };
                if !removed.used_by.is_empty() {
                    text.push_str(&format!(
                        "\nStill included by {}; edit them with `pons library profile edit --remove`.",
                        removed.used_by.join(", ")
                    ));
                }
                text
            })
        }
        Command::Library(LibraryCommand::Profile(ProfileCommand::New {
            name,
            include,
            description,
            force,
        })) => {
            let view =
                pons_api::library_profile_new(&name, &include, description.as_deref(), force)
                    .map_err(|e| anyhow!(e))?;
            out.print(&view, || render_profiles(std::slice::from_ref(&view)))
        }
        Command::Library(LibraryCommand::Profile(ProfileCommand::Edit {
            name,
            add,
            remove,
            description,
        })) => {
            let view = pons_api::library_profile_edit(&name, &add, &remove, description.as_deref())
                .map_err(|e| anyhow!(e))?;
            out.print(&view, || render_profiles(std::slice::from_ref(&view)))
        }
        Command::Library(LibraryCommand::Profile(ProfileCommand::List)) => {
            let views = pons_api::library_profile_list().map_err(|e| anyhow!(e))?;
            out.print(&views, || render_profiles(&views))
        }
        Command::Agent(AgentCommand::Start {
            lane,
            task,
            issue,
            agent,
            model,
            effort,
            preset,
            role,
            scope,
            exclusive,
            queue,
            tier,
            continue_on_failure,
            without_sandbox,
        }) => {
            pons_api::check_agent_start(&cwd, std::env::var("PONS_LANE").ok().as_deref())
                .map_err(|e| anyhow!(e))?;
            let options = pons_api::AgentStartOptions {
                lane,
                task: task.unwrap_or_default(),
                agent: agent.unwrap_or_default(),
                model,
                scope,
                exclusive,
                issue,
                subscription: None,
                effort,
                preset,
                role,
                tier,
                queue,
                continue_on_failure,
                without_sandbox,
            };
            if queue {
                let started = pons_api::agent_start_queued(&cwd, &options)
                    .await
                    .map_err(|e| anyhow!(e))?;
                return out.print(&started, || match (&started.run, &started.item) {
                    (Some(run), _) => format!(
                        "Started {} in lane {} (pid {})\n  watch: pons agent log {}",
                        run.agent, run.lane, run.pid, run.lane
                    ),
                    (None, Some(item)) => {
                        let mut text = format!(
                            "Queued {} in lane {} (position {}); it starts when the lane is idle\n  list: pons agent queue {}",
                            item.id,
                            options.lane,
                            started.position.unwrap_or(0),
                            options.lane
                        );
                        if let Some(p) = &started.paused {
                            text.push_str(&format!("\n  paused: {}", p.reason));
                        }
                        text
                    }
                    _ => "Queued".to_owned(),
                });
            }
            let run = pons_api::agent_start_with(&cwd, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&run, || {
                let mut what = run.agent.clone();
                if let Some(m) = &run.model {
                    what.push_str(&format!(" ({m}"));
                    if let Some(e) = &run.effort {
                        what.push_str(&format!(", {e} effort"));
                    }
                    what.push(')');
                } else if let Some(e) = &run.effort {
                    what.push_str(&format!(" ({e} effort)"));
                }
                let mut text = format!(
                    "Started {what} in lane {} (pid {})\n  watch: pons agent log {}\n  then:  pons review {}",
                    run.lane, run.pid, run.lane, run.lane
                );
                if let Some(p) = &run.picked {
                    text.push_str(&format!("\n  picked: {p}"));
                }
                for w in &run.warnings {
                    text.push_str(&format!("\n  warning: {w}"));
                }
                text
            })
        }
        Command::Agent(AgentCommand::Config(AgentConfigCommand::Show)) => {
            let options = pons_api::agent_options(Some(&cwd)).map_err(|e| anyhow!(e))?;
            out.print(&options, || render_agent_options(&options))
        }
        Command::Agent(AgentCommand::Config(AgentConfigCommand::Set { key, value, here })) => {
            if pons_core::agent_settings::is_owner_only_key(&key) {
                pons_api::chat::approvals::refuse_owner_only_in_runs(
                    pons_core::agent_settings::owner_only_key_name(&key),
                )
                .map_err(|e| anyhow!(e))?;
            }
            let settings = pons_api::agent_config_set(here.then_some(cwd.as_path()), &key, &value)
                .map_err(|e| anyhow!(e))?;
            out.print(&settings, || format!("Set {key} = {value}"))
        }
        Command::Agent(AgentCommand::Config(AgentConfigCommand::Unset { key, here })) => {
            if pons_core::agent_settings::is_owner_only_key(&key) {
                pons_api::chat::approvals::refuse_owner_only_in_runs(
                    pons_core::agent_settings::owner_only_key_name(&key),
                )
                .map_err(|e| anyhow!(e))?;
            }
            let settings = pons_api::agent_config_unset(here.then_some(cwd.as_path()), &key)
                .map_err(|e| anyhow!(e))?;
            out.print(&settings, || format!("Unset {key}"))
        }
        Command::Agent(AgentCommand::Queue { lane, resume }) => {
            let q = pons_api::agent_queue(&cwd, &lane, resume)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&q, || render_agent_queue(&q))
        }
        Command::Agent(AgentCommand::Unqueue { lane, id }) => {
            let q = pons_api::agent_unqueue(&cwd, &lane, &id).map_err(|e| anyhow!(e))?;
            out.print(&q, || {
                format!(
                    "Removed {id} from lane {lane}'s queue\n{}",
                    render_agent_queue(&q)
                )
            })
        }
        Command::Agent(AgentCommand::List { all }) => {
            let runs = pons_api::agent_list(if all { None } else { Some(&cwd) })
                .map_err(|e| anyhow!(e))?;
            out.print(&runs, || {
                if runs.is_empty() {
                    return "No agents started yet. Try `pons agent start <lane> -t \"...\"`."
                        .to_owned();
                }
                runs.iter()
                    .map(|r| {
                        let state = match (r.running, r.exit_code) {
                            (true, _) => "running".to_owned(),
                            (false, Some(0)) => "done".to_owned(),
                            (false, Some(c)) => format!("exit {c}"),
                            (false, None) => "stopped".to_owned(),
                        };
                        let cost = r
                            .usage
                            .as_ref()
                            .and_then(|u| u.cost_usd)
                            .map(|c| format!("~${c:.2}"))
                            .unwrap_or_default();
                        format!(
                            "{:<16} {:<8} {:<8} {:>7} {}{}{}",
                            r.lane,
                            r.agent,
                            state,
                            cost,
                            if r.kind == "fix" { "[fix] " } else { "" },
                            step_tag(r.role.as_deref(), r.tier.as_deref()),
                            first_line(&r.task)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        Command::Agent(AgentCommand::Log { lane, kb }) => {
            let log = pons_api::agent_log(&cwd, &lane, kb * 1024).map_err(|e| anyhow!(e))?;
            out.print(&log, || {
                let tag = step_tag(log.run.role.as_deref(), log.run.tier.as_deref());
                if tag.is_empty() {
                    log.output.clone()
                } else {
                    format!("{}\n{}", tag.trim_end(), log.output)
                }
            })
        }
        Command::Agent(AgentCommand::Stop { lane }) => {
            let run = pons_api::agent_stop(&cwd, &lane).map_err(|e| anyhow!(e))?;
            out.print(&run, || format!("Stopped the agent in lane {}", run.lane))
        }
        Command::Agent(AgentCommand::Send {
            lane,
            message,
            wait,
            attach,
            model,
            effort,
            actor,
        }) => {
            let from = match actor.or_else(|| std::env::var("PONS_ACTOR").ok()) {
                Some(a) => Some(a.parse::<Actor>()?.to_string()),
                None => None,
            };
            let sent = pons_api::agent_send(
                &cwd,
                &lane,
                &pons_api::AgentSendOptions {
                    text: message,
                    from,
                    from_lane: std::env::var("PONS_LANE").ok(),
                    model,
                    effort,
                    attachments: attachment_inputs(&cwd, &attach),
                },
            )
            .await
            .map_err(|e| anyhow!(e))?;
            if !wait {
                return out.print(&sent, || {
                    let what = if sent.queued {
                        "Queued; it runs when the agent's current turn ends"
                    } else {
                        "Sent; the agent is working on it"
                    };
                    format!(
                        "{what} (message {}).\n  watch: pons agent chat-log {} -f",
                        sent.id, sent.status.lane
                    )
                });
            }
            let lane = sent.status.lane.clone();
            let (entries, failed) =
                follow_agent_chat(&cwd, &out, &lane, sent.id - 1, Some(sent.id)).await?;
            if out.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "id": sent.id,
                        "entries": entries,
                    }))?
                );
            }
            match failed {
                Some(error) => bail!("the turn failed: {error}"),
                None => Ok(()),
            }
        }
        Command::Agent(AgentCommand::ChatLog {
            lane,
            since,
            limit,
            follow,
        }) => {
            let log = pons_api::agent_chat_log(&cwd, &lane, since, Some(limit), None)
                .await
                .map_err(|e| anyhow!(e))?;
            if !follow {
                return out.print(&log, || {
                    let mut text = render_chat(&log.entries);
                    if log.status.archived {
                        text.push_str("\n(archived: read-only)");
                    }
                    text
                });
            }
            print_chat(&out, &log.entries);
            let last = log.status.last_seq.max(since.unwrap_or(0));
            follow_agent_chat(&cwd, &out, &log.status.lane, last, None)
                .await
                .map(|_| ())
        }
        Command::Agent(AgentCommand::Worker { lane }) => pons_api::agent_chat_drain(&cwd, &lane)
            .await
            .map_err(|e| anyhow!(e)),
        Command::General(command) => general_command(&out, command).await,
        Command::Chat(ChatArgs {
            general,
            mut command,
        }) => {
            // Attachments are named from here, not the chat's directory.
            if let ChatCommand::Send { attach, .. } = &mut command {
                for path in attach.iter_mut() {
                    *path = cwd.join(&*path);
                }
            }
            let dir = if !general || matches!(command, ChatCommand::Threads(_)) {
                cwd.clone()
            } else if matches!(
                command,
                ChatCommand::Log { .. }
                    | ChatCommand::Open { .. }
                    | ChatCommand::Status
                    | ChatCommand::Sessions
                    | ChatCommand::Show { .. }
                    | ChatCommand::Approvals { .. }
                    | ChatCommand::Decisions { .. }
                    | ChatCommand::Briefing
                    | ChatCommand::Attachment { .. }
            ) {
                PathBuf::from(pons_api::chat::general::GENERAL_ID)
            } else {
                pons_api::chat::general::ensure().map_err(|e| anyhow!(e))?
            };
            chat_command(&dir, &out, command).await
        }
        Command::Preview(PreviewCommand::Start {
            lane,
            command,
            timeout,
        }) => {
            pons_api::chat::approvals::ask_owner_first(
                &cwd,
                "pons_preview_start",
                &serde_json::json!({ "lane": lane, "command": command }),
            )
            .await
            .map_err(|e| anyhow!(e))?;
            let options = pons_api::PreviewOptions {
                lane,
                command,
                timeout_secs: timeout,
            };
            let p = pons_api::preview_start(&cwd, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&p, || {
                format!(
                    "Preview of lane {} at {}\n  running: {} (pid {})\n  logs:    pons preview logs {}\n  stop:    pons preview stop {}",
                    p.lane, p.url, p.command, p.pid, p.lane, p.lane
                )
            })
        }
        Command::Preview(PreviewCommand::List { all }) => {
            let list = pons_api::preview_list(if all { None } else { Some(&cwd) })
                .map_err(|e| anyhow!(e))?;
            out.print(&list, || {
                if list.is_empty() {
                    return "No previews. Try `pons preview start <lane>`.".to_owned();
                }
                list.iter()
                    .map(|p| {
                        format!(
                            "{:<16} {:<10} {:<26} {}",
                            p.lane,
                            preview_state(p),
                            p.url,
                            p.command
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        Command::Preview(PreviewCommand::Status { lane }) => {
            let status = pons_api::preview_status(&cwd, &lane)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&status, || {
                let mut text = match &status.preview {
                    Some(p) => format!(
                        "Lane {}: {} at {} (pid {})\n  command: {}",
                        p.lane,
                        preview_state(p),
                        p.url,
                        p.pid,
                        p.command
                    ),
                    None => format!("Lane {}: no preview", status.lane),
                };
                match (&status.plan, &status.plan_error) {
                    (Some(plan), _) => text.push_str(&format!(
                        "\n  would run: {} (from {}, port in ${})",
                        plan.command, plan.source, plan.port_env
                    )),
                    (None, Some(e)) => text.push_str(&format!("\n  {e}")),
                    (None, None) => {}
                }
                text
            })
        }
        Command::Preview(PreviewCommand::Stop { lane }) => {
            let p = pons_api::preview_stop(&cwd, &lane).map_err(|e| anyhow!(e))?;
            out.print(&p, || format!("Stopped the preview of lane {}", p.lane))
        }
        Command::Preview(PreviewCommand::Logs { lane, kb }) => {
            let log = pons_api::preview_logs(&cwd, &lane, kb * 1024).map_err(|e| anyhow!(e))?;
            out.print(&log, || log.output.clone())
        }
        Command::Adopt => {
            let outcome: pons_engine::AdoptOutcome = call(&cwd, Request::Adopt).await?;
            out.print(&outcome, || {
                let mut text = if outcome.adopted.is_empty() {
                    "No new git commits to adopt.".to_owned()
                } else {
                    format!(
                        "Adopted {} git commit(s) onto trunk{} (now {})",
                        outcome.adopted.len(),
                        if outcome.rebased {
                            ", rebased onto the latest trunk"
                        } else {
                            ""
                        },
                        short(&outcome.trunk_commit_id)
                    )
                };
                if let Some(pending) = &outcome.pending {
                    text.push_str(&format!("\nNot adopted: {pending}"));
                }
                text
            })
        }
        Command::Fetch => {
            let f: pons_engine::FetchOutcome = call(&cwd, Request::Fetch).await?;
            let remote = f.status.remote.as_deref().unwrap_or("the remote");
            out.print(&f, || {
                let mut text = if f.fast_forwarded {
                    format!("Trunk moved forward to {remote}'s ({})", short(&f.status.trunk_commit_id))
                } else if f.rebased > 0 {
                    format!("Rebased {} unpushed landing(s) onto {remote}'s new commits", f.rebased)
                } else {
                    format!("Fetched {remote}")
                };
                text.push_str(&format!("\n{}", render_remote(&f.status)));
                if let Some(conflict) = &f.conflict {
                    text.push_str(&format!("\nConflict: {conflict}"));
                } else if f.diverged {
                    text.push_str("\nTrunk and the remote have diverged; with local authority, Pons leaves the remote alone. `pons authority git` reconciles them.");
                }
                text
            })
        }
        Command::Push { lane: Some(lane) } => {
            let p: pons_engine::LanePush = call(&cwd, Request::PushLane { lane }).await?;
            out.print(&p, || match (p.pushed, p.checkpoint) {
                (false, _) => format!("{}/{} already has lane {}", p.remote, p.branch, p.lane),
                (true, true) => format!(
                    "Saved lane {} to {}/{} as a checkpoint commit on top ({})",
                    p.lane,
                    p.remote,
                    p.branch,
                    short(&p.commit_id)
                ),
                (true, false) => format!(
                    "Saved lane {} to {}/{} ({})",
                    p.lane,
                    p.remote,
                    p.branch,
                    short(&p.commit_id)
                ),
            })
        }
        Command::Deploy { set, clear } => {
            let d: pons_api::DeploySettings = call(&cwd, Request::Deploy { set, clear }).await?;
            out.print(&d, || match &d.command {
                Some(c) => format!("deploy command: {c}"),
                None => "no deploy command: queued exits skip deploying".into(),
            })
        }
        Command::Exit(command) => {
            let request = match command {
                ExitCommand::Queue => Request::ExitQueue { from: None },
                ExitCommand::Cancel => Request::ExitCancel,
                ExitCommand::Status => Request::ExitStatus,
            };
            let state: Option<pons_api::exit::ExitState> = call(&cwd, request).await?;
            out.print(&state, || match &state {
                Some(e) => render_exit(e),
                None => "no exit queued".into(),
            })
        }
        Command::Push { lane: None } => {
            let p: pons_engine::PushOutcome = call(&cwd, Request::Push).await?;
            out.print(&p, || {
                if p.pushed {
                    format!("Pushed trunk to {} ({})", p.remote, short(&p.commit_id))
                } else {
                    format!("{} already has trunk ({})", p.remote, short(&p.commit_id))
                }
            })
        }
        Command::Unland { lane, change } => {
            let outcome: pons_engine::UnlandOutcome = call(
                &cwd,
                Request::Unland {
                    lane,
                    change_id: change.unwrap_or_default(),
                },
            )
            .await?;
            out.print(&outcome, || {
                format!(
                    "Took {} off trunk; change {} is back in lane {}.\ntrunk is at {} again.",
                    short(&outcome.unlanded_commit_id),
                    outcome.change_id,
                    outcome.lane,
                    short(&outcome.trunk_commit_id)
                )
            })
        }
        Command::AddRemote { url, name } => {
            let status: pons_engine::RemoteStatus =
                call(&cwd, Request::AddRemote { name, url }).await?;
            out.print(&status, || {
                format!(
                    "Added the git remote. `pons push` sends trunk there.\n{}",
                    render_remote(&status)
                )
            })
        }
        Command::Authority {
            set,
            remote,
            land_via,
        } => {
            let set = set.map(|a| match a {
                AuthorityArg::Git => pons_core::config::Authority::Git,
                AuthorityArg::Local => pons_core::config::Authority::Local,
            });
            let land_via = land_via.map(|v| match v {
                LandViaArg::Push => pons_core::config::LandVia::Push,
                LandViaArg::Pr => pons_core::config::LandVia::Pr,
            });
            let status: pons_engine::RemoteStatus = call(
                &cwd,
                Request::Authority {
                    set,
                    remote,
                    land_via,
                },
            )
            .await?;
            out.print(&status, || render_remote(&status))
        }
        Command::Publish { status: true, .. } => {
            let status = pons_api::publish_status(&cwd)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&status, || render_publish_status(&status))
        }
        Command::Publish {
            wait,
            timeout,
            interval,
            status: false,
            batch,
        } => {
            let options = pons_api::PublishOptions {
                wait,
                timeout_secs: timeout,
                interval_secs: interval,
                batch,
            };
            let outcome = pons_api::publish(&cwd, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&outcome, || render_publish(&outcome))?;
            if outcome.failed.is_some() || outcome.timed_out {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::LaneCleanup { set, paths, reset } => {
            if set.is_some() || paths.is_some() || reset {
                pons_api::chat::approvals::refuse_owner_only_in_runs(
                    "which build output is cleaned",
                )
                .map_err(|e| anyhow!(e))?;
            }
            let auto = set.map(|v| matches!(v, OnOff::On));
            let paths = paths.map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            });
            let s: pons_api::LaneCleanupSettings =
                call(&cwd, Request::LaneCleanup { auto, paths, reset }).await?;
            out.print(&s, || {
                let mut text = format!(
                    "automatic cleanup of finished lanes: {}\nbuild output{}: {}\nprivate folders of removed lanes go to {}",
                    if s.auto { "on" } else { "off" },
                    if s.default { " (default)" } else { "" },
                    if s.paths.is_empty() {
                        "(none)".to_owned()
                    } else {
                        s.paths.join(", ")
                    },
                    s.archive
                );
                for k in &s.kept {
                    match &k.lane {
                        Some(lane) => text.push_str(&format!(
                            "\nkept, not deleted: {} in lane {lane}: {}",
                            k.path, k.reason
                        )),
                        None => text.push_str(&format!(
                            "\nkept, not deleted: {}: {}",
                            k.path, k.reason
                        )),
                    }
                }
                text
            })
        }
        Command::BuildCache { set, max_gb } => {
            let enabled = set.map(|v| matches!(v, OnOff::On));
            if enabled.is_some() || max_gb.is_some() {
                pons_api::chat::approvals::refuse_owner_only_in_runs("the build cache")
                    .map_err(|e| anyhow!(e))?;
            }
            let s: pons_engine::BuildCacheStatus =
                call(&cwd, Request::BuildCache { enabled, max_gb }).await?;
            out.print(&s, || render_build_cache(&s))
        }
        Command::LaneClone { set, skip } => {
            let set = set.map(|v| matches!(v, OnOff::On));
            let skip = skip.map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            });
            let s: pons_api::LaneCloneSettings =
                call(&cwd, Request::LaneClone { set, skip }).await?;
            out.print(&s, || {
                let mut text = format!(
                    "copy-on-write lanes: {}",
                    if s.enabled { "on" } else { "off" }
                );
                if s.env_off {
                    text.push_str(" (but PONS_COW=off is set, so lanes get a full checkout)");
                }
                if !s.skip.is_empty() {
                    text.push_str(&format!("\nleft out of clones: {}", s.skip.join(", ")));
                }
                text
            })
        }
        Command::Checkpoints { lane } => {
            let lane = resolve_lane(&cwd, lane)?;
            let list: CheckpointList = call(&cwd, Request::Checkpoints { lane }).await?;
            out.print(&list, || render_checkpoints(&list))
        }
        Command::Undo { lane, to } => {
            let lane = resolve_lane(&cwd, lane)?;
            let undone: UndoOutcome = call(&cwd, Request::Undo { lane, to }).await?;
            out.print(&undone, || {
                let mut text = format!(
                    "Restored lane {} to checkpoint {} ({} file(s) changed)\n  undo this: pons undo {} (or --to {})",
                    undone.lane,
                    short(&undone.restored),
                    undone.files.len(),
                    undone.lane,
                    short(&undone.previous_commit_id)
                );
                if undone.has_conflict {
                    text.push_str("\n  CONFLICT: the restored files conflict with trunk changes made since; resolve them in the lane");
                }
                text
            })
        }
        Command::Scan { lane } => {
            let lane = lane.or_else(|| current_lane(&cwd));
            let scans: Vec<ScanOutcome> = call(&cwd, Request::Scan { lane }).await?;
            out.print(&scans, || render_scans(&scans))?;
            if scans.iter().any(|s| !s.findings.is_empty()) {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Note {
            lane,
            text,
            clear,
            actor,
        } => {
            let actor = match actor {
                Some(a) => Some(a.parse::<Actor>()?.to_string()),
                None if text.is_some() => {
                    Some(Actor::human(pons_platform::user_name()).to_string())
                }
                None => None,
            };
            let note: Option<HandoffNote> = call(
                &cwd,
                Request::Note {
                    lane: lane.clone(),
                    text,
                    clear,
                    actor,
                },
            )
            .await?;
            out.print(&note, || match &note {
                Some(n) => render_note(n),
                None if clear => format!("Cleared the handoff note of lane {lane}"),
                None => format!("Lane {lane} has no handoff note"),
            })
        }
        Command::Queue(QueueCommand::Add { lanes }) => {
            let queue: Vec<QueueEntry> = call(&cwd, Request::QueueAdd { lanes }).await?;
            out.print(&queue, || render_queue(&queue))
        }
        Command::Queue(QueueCommand::List) => {
            let queue: Vec<QueueEntry> = call(&cwd, Request::QueueList).await?;
            out.print(&queue, || render_queue(&queue))
        }
        Command::Queue(QueueCommand::Rm { lane }) => {
            let queue: Vec<QueueEntry> = call(&cwd, Request::QueueRemove { lane }).await?;
            out.print(&queue, || render_queue(&queue))
        }
        Command::Queue(QueueCommand::Run) => {
            let run = pons_api::queue_run(&cwd).await.map_err(|e| anyhow!(e))?;
            out.print(&run, || render_queue_run(&run))?;
            if run.results.iter().any(|r| !r.landed) {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Set(cmd) => run_set(&cwd, &out, cmd).await,
        Command::Task(cmd) => run_task(&cwd, &out, cmd).await,
        Command::Issue(cmd) => run_issue(&cwd, &out, cmd).await,
        Command::Secret(cmd) => match cmd {
            SecretCommand::Ask { .. }
            | SecretCommand::Requests { .. }
            | SecretCommand::Fill { .. }
            | SecretCommand::Decline { .. }
            | SecretCommand::Delete { .. } => secret_requests(&cwd, &out, cmd).await,
            cmd => run_secret(&cwd, &out, cmd),
        },
        Command::McpConnection(cmd) => run_mcp_connection(&cwd, &out, cmd).await,
        Command::Connector(cmd) => run_connector(&cwd, &out, cmd).await,
        Command::Account(cmd) => run_account(&cwd, &out, cmd).await,
        Command::GithubApp(cmd) => run_github_app(&cwd, &out, cmd).await,
        Command::Mcp {
            door: None,
            enforce,
            lane_binding,
        } => {
            if let Some(expected) = lane_binding {
                pons_api::check_codex_lane_binding(&cwd, &expected).map_err(anyhow::Error::msg)?;
            }
            mcp::serve(cwd, enforce).await
        }
        Command::Mcp {
            door: Some(socket), ..
        } => {
            let said = pons_api::door::connect(&socket).await;
            said.map_err(anyhow::Error::msg)?;
            std::process::exit(0)
        }
        Command::Cli(CliCommand::Status) => {
            let status = pons_api::cli_tools::status_from_here();
            out.print(&status, || render_cli_status(&status))
        }
        Command::Cli(CliCommand::Install { replace }) => {
            let outcome =
                pons_api::cli_tools::install_from_here(replace).map_err(anyhow::Error::msg)?;
            out.print(&outcome, || outcome.message.clone())
        }
        Command::Cli(CliCommand::Uninstall) => {
            let outcome = pons_api::cli_tools::uninstall_here().map_err(anyhow::Error::msg)?;
            out.print(&outcome, || outcome.message.clone())
        }
        Command::Daemon(DaemonCommand::Install { ponsd }) => {
            let message = service::install(ponsd.as_deref()).map_err(anyhow::Error::msg)?;
            out.print(
                &serde_json::json!({ "installed": true, "message": message }),
                || message,
            )
        }
        Command::Daemon(DaemonCommand::Uninstall) => {
            let message = service::uninstall().map_err(anyhow::Error::msg)?;
            out.print(
                &serde_json::json!({ "installed": false, "message": message }),
                || message,
            )
        }
        Command::Daemon(DaemonCommand::Restart) => {
            let message = service::restart().map_err(anyhow::Error::msg)?;
            out.print(
                &serde_json::json!({ "restarted": true, "message": message }),
                || message,
            )
        }
        Command::Daemon(DaemonCommand::Status) => {
            let status = service::status().await;
            out.print(&status, || service::render_status(&status))
        }
        Command::Daemon(DaemonCommand::ServeRemote {
            listen,
            tailscale,
            port,
            off,
            cf_team_domain,
            cf_aud,
            no_cf_access,
        }) => {
            let cf_access = cf_team_domain
                .zip(cf_aud)
                .map(|(team_domain, aud)| pons_core::remote::CfAccess::new(team_domain, aud));
            let result = remote::serve_remote(remote::ServeRemoteOptions {
                listen,
                tailscale,
                port,
                off,
                cf_access,
                no_cf_access,
            })
            .map_err(|e| anyhow!(e))?;
            out.print(&result, || result.message.clone())
        }
        Command::Remote(RemoteCommand::Token(TokenCommand::Import {
            name,
            scope,
            from_env,
        })) => {
            let token = read_secret_value("the token", from_env.as_deref())?;
            let record = pons_core::remote::import_token(&name, scope.into(), &token)
                .map_err(|e| anyhow!(e.to_string()))?;
            out.print(&record, || {
                format!(
                    "Stored token {} ({}, {}); only its hash is kept",
                    record.id,
                    record.name,
                    record.scope.as_str()
                )
            })
        }
        Command::Cloud(cmd) => run_cloud(cmd, &cwd, &out).await,
        Command::Device(cmd) => run_device(cmd, &cwd, &out).await,
        Command::Machines { command } => run_machines(command, &out),
        Command::Remote(RemoteCommand::Status) => {
            let status = remote::status().await.map_err(|e| anyhow!(e))?;
            out.print(&status, || remote::render_status(&status))
        }
        Command::Remote(RemoteCommand::Token(TokenCommand::Create { name, scope })) => {
            let created = remote::token_create(&name, scope.into()).map_err(|e| anyhow!(e))?;
            out.print(&created, || remote::render_created(&created))
        }
        Command::Remote(RemoteCommand::Token(TokenCommand::List)) => {
            let tokens = remote::token_list().map_err(|e| anyhow!(e))?;
            out.print(&tokens, || remote::render_tokens(&tokens))
        }
        Command::Remote(RemoteCommand::Token(TokenCommand::Rename { id, name })) => {
            let device = remote::token_rename(&id, &name).map_err(|e| anyhow!(e))?;
            out.print(&device, || {
                format!("Renamed token {} to {}", device.id, device.name)
            })
        }
        Command::Remote(RemoteCommand::Token(TokenCommand::Scope { id, scope })) => {
            let device = remote::token_scope(&id, scope.into()).map_err(|e| anyhow!(e))?;
            out.print(&device, || {
                format!(
                    "Token {} ({}) is now {}",
                    device.id, device.name, device.scope
                )
            })
        }
        Command::Remote(RemoteCommand::Push(PushCommand::List)) => {
            let devices = remote::push_list().map_err(|e| anyhow!(e))?;
            out.print(&devices, || remote::render_push_devices(&devices))
        }
        Command::Remote(RemoteCommand::Push(PushCommand::Rm { id })) => {
            let removed = remote::push_remove(&id).map_err(|e| anyhow!(e))?;
            out.print(&removed, || format!("Stopped pushes to {id}"))
        }
        Command::Remote(RemoteCommand::User(UserCommand::List)) => {
            let users = remote::user_list().map_err(|e| anyhow!(e))?;
            out.print(&users, || remote::render_users(&users))
        }
        Command::Remote(RemoteCommand::User(UserCommand::Set {
            principal,
            role,
            repo,
        })) => {
            let change = remote::user_set(&principal, role.into(), repo.as_deref())
                .map_err(|e| anyhow!(e))?;
            out.print(&change, || change.message.clone())
        }
        Command::Remote(RemoteCommand::User(UserCommand::Rm { principal, repo })) => {
            let change =
                remote::user_remove(&principal, repo.as_deref()).map_err(|e| anyhow!(e))?;
            out.print(&change, || change.message.clone())
        }
        Command::Remote(RemoteCommand::Can {
            principal,
            action,
            repo,
            scope,
        }) => {
            let action = action
                .parse()
                .map_err(|e: pons_core::ParseError| anyhow!(e.0))?;
            let decision = remote::can(&principal, action, repo.as_deref(), scope.map(Into::into))
                .map_err(|e| anyhow!(e))?;
            out.print(&decision, || remote::render_decision(&decision))
        }
        Command::Remote(RemoteCommand::Token(TokenCommand::Revoke { id })) => {
            let revoked = remote::token_revoke(&id).map_err(|e| anyhow!(e))?;
            out.print(&revoked, || {
                format!("Revoked token {} ({})", revoked.id, revoked.name)
            })
        }
        Command::Trunk(TrunkCommand::Status { check }) => {
            let status = pons_api::trunk_status(&cwd, check)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&status, || render_trunk_status(&status))
        }
        Command::Trunk(TrunkCommand::Alerts { limit }) => {
            let alerts = pons_api::trunk_alerts(limit);
            out.print(&alerts, || {
                if alerts.is_empty() {
                    return "No red-trunk alerts.".to_owned();
                }
                alerts
                    .iter()
                    .map(|a| {
                        let from = a
                            .from
                            .as_ref()
                            .map(|_| format!(" (from {})", a.host))
                            .unwrap_or_default();
                        format!(
                            "{} {}{from}\n  {}",
                            a.repo_name,
                            short(&a.head),
                            a.summary()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        Command::Trunk(TrunkCommand::ProposeRevert {
            target,
            reason,
            actor,
        }) => {
            let proposal = pons_api::propose_revert(
                &cwd,
                target.as_deref(),
                reason.as_deref(),
                actor.as_deref(),
            )
            .map_err(|e| anyhow!(e))?;
            out.print(&proposal, || {
                format!(
                    "Proposed reverting {} ({}). The owner reverts it with `pons trunk revert {}`.",
                    proposal.label,
                    short(&proposal.sha),
                    short(&proposal.sha)
                )
            })
        }
        Command::Trunk(TrunkCommand::Revert {
            target,
            no_test,
            no_publish,
        }) => {
            let options = pons_api::RevertOptions {
                test: !no_test,
                publish: !no_publish,
            };
            let outcome = pons_api::revert(&cwd, target.as_deref(), None, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&outcome, || {
                let mut text = format!(
                    "{} revert of {} in lane {}",
                    if outcome.landed {
                        "Landed the"
                    } else {
                        "Started a"
                    },
                    outcome.reverted.label(),
                    outcome.lane
                );
                if let Some(p) = &outcome.publish
                    && p.merged > 0
                {
                    text.push_str(&format!("; published ({} merged)", p.merged));
                }
                if let Some(next) = &outcome.next {
                    text.push_str(&format!("\nNext: {next}"));
                }
                text
            })?;
            if !outcome.landed {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::DiskGuard(cmd) => {
            let report = match cmd {
                DiskGuardCommand::Show { reclaimable } => {
                    pons_api::disk_guard::show(reclaimable).await
                }
                DiskGuardCommand::Clean => pons_api::disk_guard::clean_now().await,
                DiskGuardCommand::Set {
                    state,
                    warn_percent,
                    warn_gb,
                    act_percent,
                    act_gb,
                    reset,
                } => {
                    pons_api::disk_guard::set(pons_api::disk_guard::GuardChange {
                        enabled: state.map(|v| matches!(v, OnOff::On)),
                        warn_percent,
                        warn_gb,
                        act_percent,
                        act_gb,
                        reset,
                        ..Default::default()
                    })
                    .await
                }
                DiskGuardCommand::Override { minutes, end } => {
                    pons_api::disk_guard::set(pons_api::disk_guard::GuardChange {
                        allow_starts_minutes: (!end).then_some(minutes),
                        end_override: end,
                        ..Default::default()
                    })
                    .await
                }
            }
            .map_err(|e| anyhow!(e))?;
            out.print(&report, || render_disk_guard(&report))
        }
        Command::Storage { refresh } => {
            let report: pons_api::StorageReport = call(
                &cwd,
                Request::Storage {
                    refresh,
                    wait: refresh,
                },
            )
            .await?;
            out.print(&report, || render_storage(&report))
        }
        Command::Notify(NotifyCommand::List) => {
            let kinds = pons_api::notify_list().map_err(|e| anyhow!(e))?;
            out.print(&kinds, || render_notify(&kinds))
        }
        Command::Notify(NotifyCommand::Set { kind, state }) => {
            let kinds =
                pons_api::notify_set(&kind, matches!(state, OnOff::On)).map_err(|e| anyhow!(e))?;
            out.print(&kinds, || render_notify(&kinds))
        }
        Command::Notify(NotifyCommand::Test { kind, dry_run }) => {
            let test = pons_api::notify_test(kind.as_deref(), dry_run).map_err(|e| anyhow!(e))?;
            out.print(&test, || {
                let mut text = format!(
                    "{}\n  {}\n({})",
                    test.notification.title, test.notification.body, test.detail
                );
                if !test.enabled {
                    text.push_str(&format!(
                        "\nNote: {} is off, so Pons wouldn't show these.",
                        test.notification.kind
                    ));
                }
                text
            })
        }
    }
}

/// A size as the storage view says it: exact, or "up to" with what's
/// known to be the files' own.
fn storage_size(size: &pons_api::Size) -> String {
    use pons_api::lane_clean::human_bytes;
    let text = match size.own {
        _ if size.exact() => human_bytes(size.bytes),
        Some(own) => format!(
            "up to {} ({} its own)",
            human_bytes(size.bytes),
            human_bytes(own)
        ),
        None => format!("up to {}", human_bytes(size.bytes)),
    };
    // Hard-linked files with a name elsewhere: deleting frees none of it.
    if size.shared > 0 {
        format!("{text}, {} shared", human_bytes(size.shared))
    } else {
        text
    }
}

fn render_storage(r: &pons_api::StorageReport) -> String {
    let mut lines = Vec::new();
    match r.measured_at {
        None if r.measuring => lines.push("Measuring lanes now; ask again in a while.".to_owned()),
        None => lines.push(
            "Not measured yet: `pons storage --refresh` measures now (ponsd does it in the background)."
                .to_owned(),
        ),
        Some(_) => {
            lines.push(format!("Lanes: {}", storage_size(&r.total)));
            if r.measuring {
                lines.push("(measuring again now)".to_owned());
            }
        }
    }
    for lane in &r.lanes {
        let state = match (&lane.busy, lane.status.as_str()) {
            (Some(why), _) => format!("busy: {why}"),
            (None, status) => status.to_owned(),
        };
        let Some(sizes) = &lane.sizes else {
            lines.push(format!("  {} ({state}): not measured yet", lane.lane));
            continue;
        };
        if let Some(e) = &sizes.error {
            lines.push(format!("  {} ({state}): can't be measured, {e}", lane.lane));
            continue;
        }
        let mut line = format!(
            "  {} ({state}): {} = source {}, build output {}, private notes {}",
            lane.lane,
            storage_size(&sizes.total()),
            storage_size(&sizes.source),
            storage_size(&sizes.build),
            storage_size(&sizes.private),
        );
        if let Some(free) = &lane.would_free
            && free.bytes > 0
        {
            line.push_str(&format!("; cleaning frees {}", storage_size(free)));
        }
        lines.push(line);
    }
    if r.reclaimable.bytes > 0 {
        lines.push(format!(
            "Finished lanes' build output: {} (`pons lane clean --finished`)",
            storage_size(&r.reclaimable)
        ));
    }
    if let Some(trash) = &r.trash {
        lines.push(format!(
            "Trash: {} in {}",
            storage_size(trash),
            r.trash_path
        ));
    }
    if let Some(archive) = &r.archive {
        lines.push(format!(
            "Private notes archive: {} in {}",
            storage_size(archive),
            r.archive_path
        ));
    }
    if let Some(all) = &r.archive_all {
        lines.push(format!(
            "All projects' archived notes: {} in {}",
            storage_size(all),
            r.archive_all_path
        ));
    }
    lines.join("\n")
}

fn render_disk_guard(r: &pons_api::disk_guard::DiskGuardReport) -> String {
    use pons_api::lane_clean::human_bytes;
    let s = &r.settings;
    let part = |percent: f64, gb: f64| match (percent > 0.0, gb > 0.0) {
        (true, true) => format!("{percent}% or {gb} GB, whichever is smaller"),
        (true, false) => format!("{percent}%"),
        (false, true) => format!("{gb} GB"),
        (false, false) => "off".to_owned(),
    };
    let mut lines = vec![format!(
        "disk guard: {}; warn below {}, clean finished lanes below {}",
        if s.enabled { "on" } else { "off" },
        part(s.warn_percent, s.warn_gb),
        part(s.act_percent, s.act_gb)
    )];
    for v in &r.volumes {
        let mut line = format!(
            "{}: {} free of {} ({})",
            v.places
                .iter()
                .map(|p| p.path.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            human_bytes(v.free),
            human_bytes(v.total),
            v.level.as_str()
        );
        if let Some(bytes) = v.reclaimable {
            line.push_str(&format!(
                "; finished lanes' build output: {} in {} lane(s)",
                human_bytes(bytes),
                v.reclaimable_lanes
            ));
        }
        if v.reclaimable_by_hand > 0 {
            line.push_str(&format!(
                ", {} more where automatic cleanup is off",
                human_bytes(v.reclaimable_by_hand)
            ));
        }
        lines.push(line);
    }
    for c in &r.cleanups {
        lines.push(c.message.clone());
    }
    if r.cleanups.is_empty()
        && let Some(c) = &r.last_cleanup
    {
        lines.push(format!("last cleanup: {}", c.message));
    }
    if let Some(m) = &r.message {
        lines.push(m.clone());
    }
    for e in &r.errors {
        lines.push(format!("couldn't measure: {e}"));
    }
    lines.join("\n")
}

fn render_trunk_status(s: &pons_api::TrunkStatus) -> String {
    let mut lines = Vec::new();
    let what = match (&s.remote, &s.trunk) {
        (Some(remote), Some(trunk)) => format!("{remote} {trunk}"),
        _ => "trunk".to_owned(),
    };
    let health = s
        .state
        .health
        .map(|h| h.as_str())
        .unwrap_or("not checked yet");
    let mut head = format!("{what}: {health}");
    if let Some(sha) = &s.state.head {
        head.push_str(&format!(" at {}", short(sha)));
    }
    if s.watching {
        head.push_str(" (watching CI after a merge)");
    }
    lines.push(head);
    if let Some(e) = &s.state.error {
        lines.push(format!("  last check failed: {e}"));
    }
    if let Some(alert) = &s.state.alert {
        lines.push(format!("  {}", alert.summary()));
        for suspect in &alert.suspects {
            let mark = if Some(&suspect.sha) == alert.culprit.as_ref() {
                "*"
            } else {
                " "
            };
            lines.push(format!(
                "  {mark} {} {} ({})",
                short(&suspect.sha),
                suspect.label(),
                suspect.health.as_str()
            ));
        }
        if alert.culprit.is_some() {
            lines.push("  Revert the culprit (owner only): pons trunk revert".to_owned());
        }
    }
    for p in &s.state.proposals {
        let reason = p
            .reason
            .as_deref()
            .map(|r| format!(": {r}"))
            .unwrap_or_default();
        lines.push(format!(
            "  {} proposes reverting {} ({}){reason}",
            p.by,
            p.label,
            short(&p.sha)
        ));
    }
    if s.new_alert {
        let told: Vec<String> = s
            .sent
            .iter()
            .map(|d| {
                if d.ok {
                    d.device.clone()
                } else {
                    format!("{} (failed)", d.device)
                }
            })
            .collect();
        lines.push(if told.is_empty() {
            "  New alert; no paired machines to tell.".to_owned()
        } else {
            format!("  New alert; told {}.", told.join(", "))
        });
    }
    lines.join("\n")
}

fn render_account(a: &pons_core::accounts::Account) -> String {
    let mut line = format!("{:<16} {} <{}>", a.id, a.name, a.email);
    if let Some(login) = &a.login {
        line.push_str(&format!("  @{login}"));
    }
    if a.host != pons_core::accounts::DEFAULT_HOST {
        line.push_str(&format!(" on {}", a.host));
    }
    if !a.has_token {
        line.push_str("  (no token)");
    }
    if let Some(key) = &a.ssh_key {
        line.push_str(&format!("  ssh: {key}"));
    }
    line
}

fn render_repo_account(r: &pons_core::accounts::RepoAccount) -> String {
    let mut text = match (&r.account, r.source.as_str()) {
        (Some(a), "repo") => format!("This repo uses {}", render_account(a)),
        (Some(a), _) => format!("This repo uses the default account: {}", render_account(a)),
        (None, _) => "This repo uses your global git and gh setup".to_owned(),
    };
    if let Some(id) = &r.identity {
        let from = match id.source.as_str() {
            "account" => "its Pons git account".to_owned(),
            "repo-config" => "the repo's git config".to_owned(),
            "global-config" => "your global git config".to_owned(),
            "system-config" => "git's system config".to_owned(),
            "command" => "GIT_CONFIG_PARAMETERS".to_owned(),
            "fallback" => "Pons's fallback; git has no user.name/user.email".to_owned(),
            other => other.to_owned(),
        };
        let origin = match (id.source.as_str(), &id.origin) {
            ("account", _) | (_, None) => String::new(),
            (_, Some(file)) => format!(", {file}"),
        };
        text.push_str(&format!(
            "\nCommits as {} <{}> (from {from}{origin})",
            id.name, id.email
        ));
    }
    text
}

async fn run_account(cwd: &Path, out: &Output, cmd: AccountCommand) -> Result<()> {
    let e = |e: String| anyhow!(e);
    match cmd {
        AccountCommand::List => {
            let list = pons_api::account_list().map_err(e)?;
            out.print(&list, || {
                if list.accounts.is_empty() {
                    return "No git accounts; repos use your global git setup. Add one with `pons account import-gh`, `pons account login` or `pons account add`.".to_owned();
                }
                list.accounts
                    .iter()
                    .map(|a| {
                        format!(
                            "{} {}",
                            if a.default { "*" } else { " " },
                            render_account(&a.account)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        AccountCommand::Show => {
            let r = pons_api::account_show(cwd).await.map_err(e)?;
            out.print(&r, || render_repo_account(&r))
        }
        AccountCommand::Add {
            id,
            name,
            email,
            login,
            host,
            ssh_key,
            label,
            token_stdin,
            token_env,
        } => {
            let token = if token_stdin || token_env.is_some() {
                Some(read_secret_value("the token", token_env.as_deref())?)
            } else {
                None
            };
            let account = pons_api::account_add(
                pons_api::AccountAdd {
                    id,
                    label,
                    name,
                    email,
                    login,
                    host,
                    ssh_key,
                },
                token,
            )
            .await
            .map_err(e)?;
            out.print(&account, || {
                format!(
                    "Added {}\n  use it in a repo: pons account use {}",
                    render_account(&account),
                    account.id
                )
            })
        }
        AccountCommand::ImportGh {
            user,
            list,
            id,
            host,
            label,
        } => {
            if list {
                let logins = pons_api::account_gh_logins(host).await.map_err(e)?;
                return out.print(&logins, || {
                    if logins.is_empty() {
                        "gh has no logins (run `gh auth login`)".to_owned()
                    } else {
                        logins.join("\n")
                    }
                });
            }
            let account = pons_api::account_import_gh(
                user,
                pons_api::AccountAdd {
                    id,
                    label,
                    host,
                    ..Default::default()
                },
            )
            .await
            .map_err(e)?;
            out.print(&account, || {
                format!("Imported {}", render_account(&account))
            })
        }
        AccountCommand::Login {
            id,
            host,
            label,
            client_id,
            save_client_id,
        } => {
            if save_client_id {
                pons_api::account_set_client_id(client_id.as_deref()).map_err(e)?;
            }
            let start = pons_api::account_login_start(
                client_id,
                pons_api::AccountAdd {
                    id,
                    label,
                    host,
                    ..Default::default()
                },
            )
            .await
            .map_err(e)?;
            eprintln!(
                "Open {} and enter the code {}",
                start.verification_uri, start.user_code
            );
            let mut interval = start.interval.max(1);
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(interval)).await;
                let poll = pons_api::account_login_poll(start.login_id.clone())
                    .await
                    .map_err(e)?;
                interval = poll.interval.max(1);
                match poll.status.as_str() {
                    "pending" => continue,
                    "done" => {
                        let account = poll
                            .account
                            .ok_or_else(|| anyhow!("signed in, but no account came back"))?;
                        return out.print(&account, || {
                            format!("Signed in: {}", render_account(&account))
                        });
                    }
                    other => bail!("sign-in {other}"),
                }
            }
        }
        AccountCommand::Rm { id } => {
            let removed = pons_api::account_remove(&id).map_err(e)?;
            out.print(&serde_json::json!({ "removed": removed }), || {
                if removed {
                    format!("Removed {id} and its token")
                } else {
                    format!("No account named {id}")
                }
            })
        }
        AccountCommand::Default { id, clear } => {
            let default = if clear || id.is_some() {
                pons_api::account_default(id.as_deref()).map_err(e)?
            } else {
                pons_api::account_list().map_err(e)?.default
            };
            out.print(
                &serde_json::json!({ "default": default }),
                || match &default {
                    Some(id) => format!("Default account: {id}"),
                    None => {
                        "No default account: unassigned repos use your global git setup".to_owned()
                    }
                },
            )
        }
        AccountCommand::Use { account, clear } => {
            if account.is_none() && !clear {
                bail!("name an account (or `system`), or pass --clear");
            }
            let r = pons_api::account_use(cwd, account).await.map_err(e)?;
            out.print(&r, || render_repo_account(&r))
        }
    }
}

async fn run_device(cmd: DeviceCommand, cwd: &Path, out: &Output) -> Result<()> {
    use pons_api::devices;
    match cmd {
        DeviceCommand::Code { url } => {
            let code = devices::device_code(url).await.map_err(|e| anyhow!(e))?;
            out.print(&code, || {
                format!(
                    "On the new machine (Tailscale signed in, ponsd serving the tailnet), run:\n\n  {}\n\nThe code works once, for ten minutes. The app shows it as a QR code under Settings > Devices.",
                    code.command
                )
            })
        }
        DeviceCommand::Join { code, name, url } => {
            let joined = devices::device_join(&code, name, url)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&joined, || {
                format!(
                    "Joined {} ({}) as {:?}. The host runs checks here at {} when its routing rules pick this machine.",
                    joined.host, joined.host_url, joined.name, joined.url
                )
            })
        }
        DeviceCommand::AddSsh { target, name } => {
            let device =
                tokio::task::spawn_blocking(move || devices::device_add_ssh(&target, name))
                    .await?
                    .map_err(|e| anyhow!(e))?;
            out.print(&device, || {
                format!(
                    "Added {} over ssh ({}, {}): {}",
                    device.name,
                    device.ssh.as_deref().unwrap_or(""),
                    device.shell.as_deref().unwrap_or("sh"),
                    device.all_labels().join(", ")
                )
            })
        }
        DeviceCommand::List { probe } => {
            let list = tokio::task::spawn_blocking(move || devices::device_list(probe))
                .await?
                .map_err(|e| anyhow!(e))?;
            out.print(&list, || render_devices(&list))
        }
        DeviceCommand::Rm { name } => {
            let result = tokio::task::spawn_blocking(move || devices::device_remove(&name))
                .await?
                .map_err(|e| anyhow!(e))?;
            out.print(&result, || {
                format!(
                    "Removed {}{}",
                    result["removed"].as_str().unwrap_or(""),
                    if result["device_revoked_token"] == true {
                        "; it revoked the host's token"
                    } else {
                        " (it was unreachable: revoke the host- token on it with `pons remote token list`/`revoke`)"
                    }
                )
            })
        }
        DeviceCommand::Rename { name, new_name } => {
            let device = devices::device_rename(&name, &new_name).map_err(|e| anyhow!(e))?;
            out.print(&device, || format!("Renamed {name} to {}", device.name))
        }
        DeviceCommand::Label { name, add, remove } => {
            let device = devices::device_label(&name, &add, &remove).map_err(|e| anyhow!(e))?;
            out.print(&device, || {
                format!("{}: {}", device.name, device.all_labels().join(", "))
            })
        }
        DeviceCommand::Route { checks, clear } => {
            let set = (!checks.is_empty()).then_some(checks);
            let result =
                devices::device_route(cwd, "checks", set, clear).map_err(|e| anyhow!(e))?;
            out.print(&result, || {
                let targets: Vec<String> = result["routes"]["checks"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                if targets.is_empty() {
                    "Checks run here (no device rule).".to_owned()
                } else {
                    format!(
                        "Checks run on the first online of: {} (else here).",
                        targets.join(", ")
                    )
                }
            })
        }
    }
}

fn run_machines(command: Option<MachinesCommand>, out: &Output) -> Result<()> {
    use pons_api::machines;
    match command {
        None | Some(MachinesCommand::List) => {
            let list = machines::list().map_err(|e| anyhow!(e))?;
            out.print(&list, || render_machines(&list))
        }
        Some(MachinesCommand::Allow { machine }) => {
            let done = machines::allow(&machine).map_err(|e| anyhow!(e))?;
            out.print(&done, || match done["note"].as_str() {
                Some(why) => format!("{machine} may connect again, unless {why} still"),
                None => format!("{machine} may connect again"),
            })
        }
        Some(MachinesCommand::General { machine }) => {
            let done = machines::general::choose(&machine).map_err(|e| anyhow!(e))?;
            out.print(&done, || {
                let name = done["name"].as_str().unwrap_or(&machine);
                format!("General lives on {name}")
            })
        }
    }
}

fn render_machines(list: &[pons_api::machines::Machine]) -> String {
    use pons_api::machines::State;
    let mut lines = Vec::new();
    for m in list {
        let state = match (m.this, m.state, m.last_seen) {
            (true, _, _) => "this machine".to_owned(),
            (_, State::Connected, _) => "connected".to_owned(),
            (_, State::Connecting, _) => "connecting".to_owned(),
            (_, State::Offline, Some(at)) => format!("offline (seen {})", ago(at)),
            (_, State::Offline, None) => "offline".to_owned(),
            (_, State::Refused, _) if m.removed => "removed".to_owned(),
            (_, State::Refused, _) => "doesn't let this machine in".to_owned(),
            (_, State::Excluded, _) => "shared, so kept apart".to_owned(),
        };
        let general = if m.general_home {
            ", General lives here"
        } else {
            ""
        };
        lines.push(format!("{:<24} {state}{general}", m.name));
        if let Some(e) = &m.error {
            lines.push(format!("  {e}"));
        }
        if m.removed {
            lines.push(format!(
                "  you removed it here; let it back in with `pons machines allow {}`",
                m.id
            ));
        }
        let repos: Vec<&str> = m.repos.iter().filter_map(|r| r["name"].as_str()).collect();
        if !repos.is_empty() {
            lines.push(format!("  projects: {}", repos.join(", ")));
        }
    }
    if list.len() == 1 {
        lines.push(
            "No other machines yet. They show up by themselves: sign in to the same Tailscale account there, with Pons running."
                .to_owned(),
        );
    }
    lines.join("\n")
}

fn render_devices(list: &pons_api::devices::DeviceList) -> String {
    let mut out = String::new();
    if list.devices.is_empty() {
        out.push_str("No devices yet. On this machine run `pons device code`, then `pons device join <code>` on the other one.\n");
    }
    for d in &list.devices {
        let state = if d.online {
            "online".to_owned()
        } else {
            match d.last_seen {
                Some(ts) => format!("offline (seen {})", ago(ts)),
                None => "offline".to_owned(),
            }
        };
        let address = match &d.ssh {
            Some(target) => format!("ssh {target}"),
            None => d.url.clone(),
        };
        out.push_str(&format!("{:<16} {:<22} {}\n", d.name, state, address));
        out.push_str(&format!("  labels: {}\n", d.labels.join(", ")));
        if let Some(run) = &d.last_run {
            out.push_str(&format!(
                "  last run: {} {} ({}, {})\n",
                run.lane,
                run.state,
                run.summary,
                ago(run.started_at)
            ));
        }
    }
    for (repo, routes) in &list.routes {
        if !routes.checks.is_empty() {
            out.push_str(&format!(
                "checks for {repo}: {}\n",
                routes.checks.join(" > ")
            ));
        }
    }
    for h in &list.joined {
        out.push_str(&format!("joined host {} ({})\n", h.host, h.url));
    }
    out.trim_end().to_owned()
}

async fn run_cloud(cmd: CloudCommand, cwd: &Path, out: &Output) -> Result<()> {
    match cmd {
        CloudCommand::Connect {
            url,
            host,
            token_env,
            cf_client_id,
            cf_secret_env,
        } => {
            let token = read_secret_value("the device token", token_env.as_deref())?;
            let cf_secret = match (&cf_client_id, cf_secret_env) {
                (Some(_), Some(var)) => Some(
                    std::env::var(&var)
                        .map_err(|_| anyhow!("environment variable {var} is not set"))?,
                ),
                (Some(_), None) => Some(read_secret_value("the Access client secret", None)?),
                (None, Some(_)) => bail!("--cf-secret-env needs --cf-client-id"),
                (None, None) => None,
            };
            let status = pons_api::cloud::cloud_connect(pons_api::cloud::ConnectOptions {
                name: host,
                url,
                token,
                cf_client_id,
                cf_secret,
            })
            .map_err(|e| anyhow!(e))?;
            out.print(&status, || {
                format!("Connected.\n{}", render_cloud_host(&status))
            })
        }
        CloudCommand::Status { host } => {
            let hosts = pons_api::cloud::cloud_status(host.as_deref()).map_err(|e| anyhow!(e))?;
            out.print(&hosts, || {
                if hosts.is_empty() {
                    "Not connected to a cloud host (pons cloud connect <url>)".to_owned()
                } else {
                    hosts
                        .iter()
                        .map(render_cloud_host)
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            })
        }
        CloudCommand::Disconnect { host } => {
            let result =
                pons_api::cloud::cloud_disconnect(host.as_deref()).map_err(|e| anyhow!(e))?;
            out.print(&result, || {
                format!(
                    "Disconnected from {} ({}); its secrets were deleted from the keychain",
                    result["name"].as_str().unwrap_or(""),
                    result["url"].as_str().unwrap_or("")
                )
            })
        }
        CloudCommand::Repos { host } => {
            let repos = pons_api::cloud::cloud_repos(host.as_deref()).map_err(|e| anyhow!(e))?;
            out.print(&repos, || {
                let list = repos.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    return "No repos on the host yet (pons cloud host-clone <git url>)".to_owned();
                }
                list.iter()
                    .map(|r| {
                        let remote = r["remote_url"].as_str().unwrap_or("local only");
                        format!("{}  ({remote})", r["name"].as_str().unwrap_or(""))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        CloudCommand::HostClone { url, name, host } => {
            let info = pons_api::cloud::cloud_host_clone(host.as_deref(), &url, name.as_deref())
                .map_err(|e| anyhow!(e))?;
            out.print(&info, || {
                format!(
                    "The host cloned {url} as {}\n  clone it here: pons cloud clone {}",
                    info["name"].as_str().unwrap_or(""),
                    info["name"].as_str().unwrap_or("")
                )
            })
        }
        CloudCommand::Clone { repo, dest, host } => {
            let dest = cwd.join(dest.unwrap_or_else(|| PathBuf::from(&repo)));
            let info = pons_api::cloud::cloud_clone(host.as_deref(), &repo, &dest)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&info, || {
                format!(
                    "Cloned {repo} from {} into {}\n  trunk: {} (remote `cloud` owns it)",
                    info["cloud_host"].as_str().unwrap_or(""),
                    info["root"].as_str().unwrap_or(""),
                    info["trunk"].as_str().unwrap_or("")
                )
            })
        }
    }
}

fn render_cloud_host(h: &pons_api::cloud::HostStatus) -> String {
    let mut line = format!("{}  {}", h.name, h.url);
    if h.reachable {
        line.push_str(&format!(
            "\n  reachable, ponsd {}",
            h.version.as_deref().unwrap_or("?")
        ));
    } else {
        line.push_str("\n  not reachable");
    }
    if let Some(who) = &h.whoami {
        line.push_str(&format!(
            "\n  token: {} ({}), role: {}",
            who["name"].as_str().unwrap_or("?"),
            who["scope"].as_str().unwrap_or("?"),
            who["effective"].as_str().unwrap_or("?")
        ));
    }
    if h.cf_access {
        line.push_str("\n  through Cloudflare Access (service token)");
    }
    if let Some(e) = &h.error {
        line.push_str(&format!("\n  error: {e}"));
    }
    line
}

/// A secret's value from an environment variable, or stdin (no echo on a terminal).
fn read_secret_value(name: &str, from_env: Option<&str>) -> Result<String> {
    use std::io::{IsTerminal as _, Read as _};
    if let Some(var) = from_env {
        return std::env::var(var).map_err(|_| anyhow!("environment variable {var} is not set"));
    }
    let mut value = String::new();
    if std::io::stdin().is_terminal() {
        eprint!("Value for {name} (not shown): ");
        let read = pons_platform::console::without_echo(|| std::io::stdin().read_line(&mut value))?;
        eprintln!();
        read.context("reading the value")?;
    } else {
        std::io::stdin()
            .read_to_string(&mut value)
            .context("reading the value from stdin")?;
    }
    let value = value.trim_end_matches(['\n', '\r']).to_owned();
    if value.is_empty() {
        bail!("no value given for {name} (pipe it on stdin or use --from-env VAR)");
    }
    Ok(value)
}

fn render_secret(s: &pons_core::broker::SecretMeta) -> String {
    let mut line = format!(
        "{:<24} v{:<3} {:<10} grants: {}",
        s.name,
        s.version,
        if s.global { "global" } else { "repos" },
        if s.grants.is_empty() {
            "none".to_owned()
        } else {
            s.grants.join(", ")
        }
    );
    if !s.global {
        line.push_str(&format!("\n{:<24} in: {}", "", s.repos.join(", ")));
    }
    line
}

fn render_mcp_connection(c: &pons_api::mcp_connections::ConnectionInfo) -> String {
    let conn = &c.connection;
    let here = match c.in_scope {
        Some(true) => ", allowed here",
        Some(false) => ", not allowed here",
        None => "",
    };
    format!(
        "{:<20} {} ({}, {}{here})\n{:<20} access: {}",
        conn.name,
        conn.url,
        conn.auth,
        c.status_text,
        "",
        conn.access_label()
    )
}

fn render_mcp_connection_status(s: &pons_api::mcp_connections::ConnectionStatus) -> String {
    let conn = &s.info.connection;
    let name = &conn.name;
    let mut text = format!("{name}: {}", s.info.status_text);
    match s.info.status.as_str() {
        "signed_out" | "expired" => {
            text.push_str(&format!(" (pons mcp-connection sign-in {name})"))
        }
        "missing_secret" => {
            if let Some(secret) = conn.auth.secret() {
                text.push_str(&format!(" (pons secret set {secret})"));
            }
        }
        _ => {}
    }
    if let Some(oauth) = &conn.oauth {
        text.push_str(&format!("\n  signed in with {}", oauth.issuer));
        if s.info.status == "ready" && oauth.refreshable {
            text.push_str("; Pons refreshes the sign-in itself");
        }
    }
    if let Some(sign_in) = &s.sign_in {
        match sign_in.sign_in.as_str() {
            "pending" => text.push_str(&format!(
                "\n  a sign-in is waiting for the browser: {}",
                sign_in.url.as_deref().unwrap_or_default()
            )),
            "failed" => text.push_str(&format!(
                "\n  the last sign-in failed: {}",
                sign_in.error.as_deref().unwrap_or_default()
            )),
            _ => {}
        }
    }
    if let Some(check) = &s.check {
        text.push_str(&match (check.check.as_str(), check.tools) {
            ("ok", Some(tools)) => format!(
                "\n  its server answered: {tools} tool{}",
                if tools == 1 { "" } else { "s" }
            ),
            (kind, _) => format!(
                "\n  checking its server: {kind}: {}",
                check.error.as_deref().unwrap_or_default()
            ),
        });
    }
    text.push_str(&format!("\n  access: {}", conn.access_label()));
    text
}

fn render_connector_list(list: &pons_api::connectors::ConnectorList) -> String {
    let mut lines = Vec::new();
    for c in &list.clients {
        if !c.installed {
            lines.push(format!("({} isn't installed)", c.label));
        }
    }
    if list.connectors.is_empty() {
        lines.push(
            "No MCP servers in Claude Code's or Codex's config. Add one with `pons connector add NAME URL`.".into(),
        );
    }
    for c in &list.connectors {
        let s = &c.server;
        let place = match (&s.project, s.scope.as_str()) {
            (Some(p), scope) => format!("{scope}: {p}"),
            (None, scope) => scope.to_owned(),
        };
        let target = s
            .url
            .clone()
            .or_else(|| s.command.clone())
            .unwrap_or_default();
        lines.push(format!(
            "{:<24} {:<6} {:<8} {:<14} {}  ({place})",
            s.name,
            s.client.as_str(),
            s.transport,
            c.status_text,
            target
        ));
    }
    for s in list
        .sign_ins
        .iter()
        .filter(|s| s.state == pons_api::connectors::SignInState::Running)
    {
        lines.push(format!(
            "signing in: {} ({}), waiting for the browser",
            s.name,
            s.client.label()
        ));
    }
    for e in &list.errors {
        lines.push(format!("! {e}"));
    }
    if list.checked_at.is_none() {
        lines.push("Status not checked yet: `pons connector list --refresh`.".into());
    }
    lines.join("\n")
}

fn render_connector_changed(what: &str, changed: &pons_api::connectors::Changed) -> String {
    changed
        .results
        .iter()
        .map(|r| match &r.error {
            None => format!("{what} {} ({})", changed.name, r.client.label()),
            Some(e) => format!("! {e}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn run_connector(cwd: &Path, out: &Output, cmd: ConnectorCommand) -> Result<()> {
    use pons_api::connectors::{self as conn, SignInState};
    let actor = std::env::var("PONS_ACTOR")
        .ok()
        .filter(|a| !a.trim().is_empty());
    // Signing in, cancelling and signing out name the person (ponsd doesn't
    // assume one): $PONS_ACTOR, else you in your terminal. Runs, and agent
    // actors, are refused before anything is sent.
    let person = actor
        .clone()
        .unwrap_or_else(|| pons_core::Actor::human(pons_platform::user_name()).to_string());
    let settings_from_run = |what: &str| -> Result<()> {
        if pons_api::chat::approvals::in_run() {
            return Err(anyhow!(
                "{what} changes the owner's Claude Code and Codex config: from a chat or agent use the {} tool, which asks the owner first",
                if what.starts_with("adding") {
                    "pons_connector_add"
                } else {
                    "pons_connector_remove"
                }
            ));
        }
        Ok(())
    };
    match cmd {
        ConnectorCommand::List { refresh } => {
            if refresh {
                eprintln!("Checking servers with the CLIs (a few seconds)…");
            }
            let list = conn::list(refresh).await.map_err(|e| anyhow!(e))?;
            out.print(&list, || render_connector_list(&list))
        }
        ConnectorCommand::Add { name, url, clients } => {
            settings_from_run("adding an MCP server")?;
            let changed = conn::add(&name, &url, clients)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&changed, || render_connector_changed("Added", &changed))
        }
        ConnectorCommand::Rm {
            name,
            client,
            scope,
            project,
        } => {
            settings_from_run("removing an MCP server")?;
            let changed = conn::remove(&name, client, scope, project)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&changed, || render_connector_changed("Removed", &changed))
        }
        ConnectorCommand::SignIn {
            name,
            client,
            scope,
            project,
            request,
            no_wait,
        } => {
            // A chat card names its server for each client.
            let card = request.and_then(pons_api::chat::connector_requests::find);
            let clients: Vec<String> = match client {
                Some(c) => vec![c],
                None => conn::list(false)
                    .await
                    .map_err(|e| anyhow!(e))?
                    .connectors
                    .iter()
                    .filter(|c| c.server.name == name && c.can_sign_in)
                    .filter(|c| scope.is_none() || Some(&c.server.scope) == scope.as_ref())
                    .filter(|c| project.is_none() || c.server.project == project)
                    .map(|c| c.server.client.as_str().to_owned())
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            };
            if clients.is_empty() {
                return Err(anyhow!(
                    "neither Claude Code nor Codex has an MCP server named {name:?} that signs in in the browser"
                ));
            }
            let mut finished = Vec::new();
            for client in clients {
                let on_card = card.as_ref().and_then(|r| {
                    r.servers
                        .iter()
                        .find(|s| s.client.as_str() == client)
                        .cloned()
                });
                let target = match on_card {
                    Some(s) if scope.is_none() && project.is_none() => conn::Target {
                        name: name.clone(),
                        client: client.clone(),
                        scope: Some(s.scope),
                        project: s.project,
                    },
                    _ => conn::Target {
                        name: name.clone(),
                        client: client.clone(),
                        scope: scope.clone(),
                        project: project.clone(),
                    },
                };
                let started = conn::sign_in(target, request, &person)
                    .await
                    .map_err(|e| anyhow!(e))?;
                if no_wait {
                    finished.push(started);
                    continue;
                }
                eprintln!(
                    "Signing in to {name} for {}: finish in your browser…",
                    started.client.label()
                );
                let done = loop {
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    let list = conn::list(false).await.map_err(|e| anyhow!(e))?;
                    match list.sign_ins.into_iter().find(|s| s.id == started.id) {
                        Some(s) if s.state == SignInState::Running => continue,
                        Some(s) => break s,
                        None => {
                            return Err(anyhow!("ponsd lost track of the sign-in; start again"));
                        }
                    }
                };
                finished.push(done);
            }
            out.print(&finished, || {
                finished
                    .iter()
                    .map(|s| match s.state {
                        SignInState::Running => {
                            format!(
                                "Signing in to {} ({}): see `pons connector list`",
                                s.name,
                                s.client.label()
                            )
                        }
                        SignInState::SignedIn => {
                            format!("Signed in to {} ({})", s.name, s.client.label())
                        }
                        _ => format!(
                            "! Signing in to {} ({}) didn't work: {}",
                            s.name,
                            s.client.label(),
                            s.error.as_deref().unwrap_or("it didn't finish")
                        ),
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        ConnectorCommand::Cancel {
            name,
            client,
            scope,
            project,
        } => {
            let target = conn::Target {
                name,
                client,
                scope,
                project,
            };
            let s = conn::cancel(target, &person)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&s, || {
                format!(
                    "Cancelling the sign-in to {} ({})",
                    s.name,
                    s.client.label()
                )
            })
        }
        ConnectorCommand::SignOut {
            name,
            client,
            scope,
            project,
        } => {
            let target = conn::Target {
                name,
                client,
                scope,
                project,
            };
            let changed = conn::sign_out(target, &person)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&changed, || {
                render_connector_changed("Signed out of", &changed)
            })
        }
        ConnectorCommand::Ask {
            name,
            reason,
            clients,
            lane,
        } => {
            let (root, lane) =
                pons_api::chat::secrets::ask_target(cwd, lane).map_err(|e| anyhow!(e))?;
            let by = pons_api::chat::approvals::run_actor().or(actor);
            let asked = dispatch(
                &root,
                Request::ChatConnectorAsk {
                    name,
                    clients,
                    reason,
                    lane,
                    by,
                },
            )
            .await
            .map_err(|e| anyhow!(e))?;
            out.print(&asked, || {
                asked["next"]
                    .as_str()
                    .unwrap_or("Asked the owner.")
                    .to_owned()
            })
        }
        ConnectorCommand::Decline { id } => {
            if pons_api::chat::approvals::in_run() {
                return Err(anyhow!("only the owner dismisses a sign-in card"));
            }
            let root = pons_api::chat::connector_requests::find(id)
                .map(|r| PathBuf::from(r.repo))
                .ok_or_else(|| anyhow!("no connector sign-in request #{id}"))?;
            let declined = dispatch(&root, Request::ChatConnectorDecline { id, by: actor })
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&declined, || format!("Dismissed sign-in request #{id}"))
        }
    }
}

async fn run_mcp_connection(cwd: &Path, out: &Output, cmd: McpConnectionCommand) -> Result<()> {
    use pons_api::mcp_connections as conns;
    let actor = std::env::var("PONS_ACTOR")
        .ok()
        .filter(|a| !a.trim().is_empty());
    match cmd {
        McpConnectionCommand::List => {
            let list = conns::connection_list(cwd).map_err(|e| anyhow!(e))?;
            out.print(&list, || {
                if list.is_empty() {
                    return "No MCP connections. Add one with `pons mcp-connection add NAME URL --auth secret:NAME`.".to_owned();
                }
                list.iter()
                    .map(render_mcp_connection)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        McpConnectionCommand::Add {
            name,
            url,
            auth,
            transport,
        } => {
            let added = conns::connection_add(&name, &url, transport.as_deref(), &auth)
                .map_err(|e| anyhow!(e))?;
            out.print(&added, || {
                format!(
                    "Added {} ({}, {})\n  let a repo use it: pons mcp-connection grant {} --repo <path>",
                    added.connection.name, added.connection.url, added.status, added.connection.name
                )
            })
        }
        McpConnectionCommand::Rm { name } => {
            let removed = conns::connection_remove(&name)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&removed, || {
                if !removed.removed {
                    return format!("No MCP connection named {name}");
                }
                let tokens = match removed.tokens.as_deref() {
                    Some("revoked") => "; its sign-in was revoked and deleted".to_owned(),
                    Some("deleted") => format!(
                        "; its sign-in was deleted{}",
                        removed
                            .note
                            .as_deref()
                            .map(|n| format!(" ({n})"))
                            .unwrap_or_default()
                    ),
                    _ => String::new(),
                };
                format!("Removed {name}{tokens}")
            })
        }
        McpConnectionCommand::SignIn {
            name,
            no_browser,
            no_wait,
        } => {
            let started = conns::connection_sign_in(&name, actor.as_deref())
                .await
                .map_err(|e| anyhow!(e))?;
            let url = started.url.clone().unwrap_or_default();
            eprintln!("Sign in to {name} in your browser:\n  {url}");
            if !no_browser && !open_in_browser(&url) {
                eprintln!("(Couldn't open a browser; open the address above.)");
            }
            if no_wait {
                return out.print(&started, || {
                    format!("Waiting for the browser; see `pons mcp-connection status {name}`.")
                });
            }
            eprintln!("Waiting for you to finish in the browser…");
            let give_up = started.expires_at.unwrap_or(0) + 5;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                let progress = conns::connection_sign_in_status(&name)
                    .await
                    .map_err(|e| anyhow!(e))?;
                match progress.sign_in.as_str() {
                    "pending" if pons_core::mcp_connections::now() <= give_up => continue,
                    "connected" => {
                        let status = conns::connection_status(cwd, &name)
                            .await
                            .map_err(|e| anyhow!(e))?;
                        return out.print(&status, || {
                            format!("Signed in to {name}: {}", status.info.status_text)
                        });
                    }
                    "failed" => {
                        return Err(anyhow!(
                            "signing in to {name} failed: {}",
                            progress.error.unwrap_or_default()
                        ));
                    }
                    _ => {
                        return Err(anyhow!("signing in to {name} didn't finish; start again"));
                    }
                }
            }
        }
        McpConnectionCommand::Status { name, check } => {
            let mut status = conns::connection_status(cwd, &name)
                .await
                .map_err(|e| anyhow!(e))?;
            if check {
                status.check = Some(
                    conns::connection_check(&name, actor.as_deref())
                        .await
                        .map_err(|e| anyhow!(e))?,
                );
            }
            out.print(&status, || render_mcp_connection_status(&status))
        }
        McpConnectionCommand::Grant { name, repo, all } => {
            let conn = conns::connection_grant(cwd, &name, repo.as_deref(), all, actor.as_deref())
                .map_err(|e| anyhow!(e))?;
            out.print(&conn, || {
                format!("{} may be used by: {}", conn.name, conn.access_label())
            })
        }
        McpConnectionCommand::Revoke { name, repo, all } => {
            let conn = conns::connection_revoke(cwd, &name, repo.as_deref(), all, actor.as_deref())
                .map_err(|e| anyhow!(e))?;
            out.print(&conn, || {
                format!("{} may be used by: {}", conn.name, conn.access_label())
            })
        }
    }
}

fn run_secret(cwd: &Path, out: &Output, cmd: SecretCommand) -> Result<()> {
    let actor = std::env::var("PONS_ACTOR")
        .ok()
        .filter(|a| !a.trim().is_empty());
    match cmd {
        SecretCommand::Set {
            name,
            repo,
            global,
            from_env,
            description,
        } => {
            let value = read_secret_value(&name, from_env.as_deref())?;
            let meta = pons_api::secret_set(
                cwd,
                &name,
                &value,
                &pons_api::ScopeArgs { repo, global },
                description.as_deref(),
            )
            .map_err(|e| anyhow!(e))?;
            out.print(&meta, || {
                format!(
                    "Stored {} (v{}, {}) in the keychain\n  grant it: pons secret grant {} --to agent:claude\n  use it:   pons secret run -- <cmd>",
                    meta.name,
                    meta.version,
                    meta.scope_label(),
                    meta.name
                )
            })
        }
        SecretCommand::List => {
            let list = pons_api::secret_list(cwd).map_err(|e| anyhow!(e))?;
            out.print(&list, || {
                if list.is_empty() {
                    return "No secrets. Add one with `pons secret set NAME` (value on stdin) or `pons secret import-env .env`.".to_owned();
                }
                list.iter()
                    .map(|s| {
                        let mut text = render_secret(&s.meta);
                        for r in &s.stale_runs {
                            text.push_str(&format!(
                                "\n{:<24} stale: {} in lane {} got v{} (restart it for the new value)",
                                "", r.agent, r.lane, r.version
                            ));
                        }
                        text
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        SecretCommand::Rm { name } => {
            let removed = pons_api::secret_remove(&name).map_err(|e| anyhow!(e))?;
            out.print(&serde_json::json!({ "removed": removed }), || {
                if removed {
                    format!("Deleted {name}")
                } else {
                    format!("No secret named {name}")
                }
            })
        }
        SecretCommand::Grant { name, to } => {
            let meta =
                pons_api::secret_grant(&name, &to, actor.as_deref()).map_err(|e| anyhow!(e))?;
            out.print(&meta, || {
                format!("{} grants: {}", meta.name, meta.grants.join(", "))
            })
        }
        SecretCommand::Revoke { name, from } => {
            let meta = pons_api::secret_revoke(&name, &from).map_err(|e| anyhow!(e))?;
            out.print(&meta, || {
                format!(
                    "Revoked {from} from {}; new runs won't get it (grants: {})",
                    meta.name,
                    if meta.grants.is_empty() {
                        "none".to_owned()
                    } else {
                        meta.grants.join(", ")
                    }
                )
            })
        }
        SecretCommand::Rotate { name, from_env } => {
            let value = read_secret_value(&name, from_env.as_deref())?;
            let meta = pons_api::secret_rotate(&name, &value).map_err(|e| anyhow!(e))?;
            out.print(&meta, || {
                format!(
                    "Rotated {} to v{}; agents still running with the old value show as stale in `pons secret list`",
                    meta.name, meta.version
                )
            })
        }
        SecretCommand::ImportEnv {
            path,
            repo,
            global,
            replace,
        } => {
            let outcome = pons_api::secret_import_env(
                cwd,
                &path,
                &pons_api::ScopeArgs { repo, global },
                replace,
            )
            .map_err(|e| anyhow!(e))?;
            out.print(&outcome, || {
                let mut text = format!(
                    "Imported {} secret(s) from {}: {}",
                    outcome.imported.len(),
                    outcome.file,
                    outcome.imported.join(", ")
                );
                for s in &outcome.skipped {
                    text.push_str(&format!("\n  skipped {} ({})", s.name, s.reason));
                }
                if outcome.replaced {
                    text.push_str("\nThe file now holds pons-secret:<NAME> references instead of values.");
                } else if !outcome.imported.is_empty() {
                    text.push_str("\nThe file still holds the values. Run again with --replace to swap them for references.");
                }
                text
            })
        }
        SecretCommand::Run {
            lane,
            secrets,
            timeout,
            command,
        } => {
            let lane = lane.or_else(|| current_lane(cwd));
            let captured = out.json || !secrets.is_empty();
            let outcome = pons_api::secret_run(
                cwd,
                &command,
                &pons_api::SecretRunOptions {
                    lane,
                    actor,
                    capture: out.json,
                    timeout: timeout.map(std::time::Duration::from_secs),
                    pasted: secrets,
                },
            )
            .map_err(|e| anyhow!(e))?;
            if out.json {
                out.print(&outcome, String::new)?;
            } else if captured {
                // Redacted already: values show as [secret:NAME].
                use std::io::Write as _;
                if let Some(text) = &outcome.stdout {
                    let _ = std::io::stdout().write_all(text.as_bytes());
                }
                if let Some(text) = &outcome.stderr {
                    let _ = std::io::stderr().write_all(text.as_bytes());
                }
            }
            if !out.json && !outcome.missing.is_empty() {
                eprintln!(
                    "pons: no keychain value for {} (set it with `pons secret set`)",
                    outcome.missing.join(", ")
                );
            }
            if outcome.exit_code != Some(0) {
                std::process::exit(outcome.exit_code.unwrap_or(1));
            }
            Ok(())
        }
        SecretCommand::Ask { .. }
        | SecretCommand::Requests { .. }
        | SecretCommand::Fill { .. }
        | SecretCommand::Decline { .. }
        | SecretCommand::Delete { .. } => unreachable!("handled by secret_requests"),
    }
}

fn render_secret_request(r: &pons_api::chat::secrets::SecretRequest) -> String {
    use pons_api::chat::secrets::RequestStatus;
    let status = match r.status {
        RequestStatus::Open => "open".to_owned(),
        RequestStatus::Saved => format!(
            "saved for {} ({}{})",
            r.place(),
            r.lasts_text(),
            if r.uses > 0 {
                format!(", used {}x", r.uses)
            } else {
                String::new()
            }
        ),
        RequestStatus::Declined => "declined".to_owned(),
        RequestStatus::Expired => "expired".to_owned(),
        RequestStatus::Gone => format!("gone ({})", r.gone_reason.as_deref().unwrap_or("deleted")),
    };
    let chat = r
        .lane
        .as_deref()
        .map(|l| format!("lane {l}"))
        .unwrap_or_else(|| "chat".to_owned());
    let mut line = format!(
        "#{:<4} {:<24} {:<6} {status}\n      {}",
        r.id, r.name, chat, r.reason
    );
    if let Some(e) = &r.error {
        line.push_str(&format!(
            "\n      deleting it from the keychain failed (tried again): {e}"
        ));
    }
    line
}

fn ask_target(cwd: &Path, lane: Option<String>) -> Result<(PathBuf, Option<String>)> {
    pons_api::chat::secrets::ask_target(cwd, lane).map_err(|e| anyhow!(e))
}

/// The repo a request is in, to send its answer there.
fn request_repo(id: u64) -> Result<PathBuf> {
    pons_api::chat::secrets::find(id)
        .map(|r| PathBuf::from(r.repo))
        .ok_or_else(|| {
            anyhow!("no secret request #{id} on this computer (see `pons secret requests --all`)")
        })
}

async fn secret_requests(cwd: &Path, out: &Output, cmd: SecretCommand) -> Result<()> {
    use pons_api::chat::secrets::{SecretAnswered, SecretAsked, SecretRequest};
    let owners = |what: &str| {
        pons_api::chat::approvals::refuse_owner_only_in_runs(what).map_err(|e| anyhow!(e))
    };
    match cmd {
        SecretCommand::Ask {
            name,
            reason,
            scope,
            lane,
        } => {
            let (root, lane) = ask_target(cwd, lane)?;
            let by = pons_api::chat::approvals::run_actor();
            let asked: SecretAsked = call(
                &root,
                Request::ChatSecretAsk {
                    name,
                    reason,
                    scope,
                    lane,
                    by,
                },
            )
            .await?;
            out.print(&asked, || {
                format!(
                    "{} secret request #{} for {}.\n{}",
                    if asked.already_open {
                        "Still waiting on"
                    } else {
                        "Asked the owner:"
                    },
                    asked.request.id,
                    asked.request.name,
                    asked.next
                )
            })
        }
        SecretCommand::Requests { lane, all } => {
            let (root, lane) = if lane.is_some() || all {
                ask_target(cwd, lane)?
            } else {
                ask_target(cwd, current_lane(cwd))?
            };
            let list: Vec<SecretRequest> = call(&root, Request::ChatSecrets { lane, all }).await?;
            out.print(&list, || {
                if list.is_empty() {
                    "No secret requests.".to_owned()
                } else {
                    list.iter()
                        .map(render_secret_request)
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            })
        }
        SecretCommand::Fill {
            id,
            scope,
            expires,
            from_env,
        } => {
            owners("filling in a secret request")?;
            let repo = request_repo(id)?;
            let value = read_secret_value(&format!("request #{id}"), from_env.as_deref())?;
            let answered: SecretAnswered = call(
                &repo,
                Request::ChatSecretFill {
                    id,
                    value: pons_core::broker::SecretValue::new(value),
                    scope,
                    lasts: expires,
                    by: None,
                },
            )
            .await?;
            out.print(&answered, || {
                format!(
                    "Saved {} in the keychain for {} ({}). The chat never gets the value.",
                    answered.request.name,
                    answered.request.place(),
                    answered.request.lasts_text()
                )
            })
        }
        SecretCommand::Decline { id } => {
            owners("declining a secret request")?;
            let repo = request_repo(id)?;
            let answered: SecretAnswered =
                call(&repo, Request::ChatSecretDecline { id, by: None }).await?;
            out.print(&answered, || {
                format!("Declined secret request #{id} ({}).", answered.request.name)
            })
        }
        SecretCommand::Delete { id } => {
            owners("deleting a saved secret")?;
            let repo = request_repo(id)?;
            let answered: SecretAnswered =
                call(&repo, Request::ChatSecretDelete { id, by: None }).await?;
            out.print(&answered, || match &answered.request.error {
                Some(e) => format!(
                    "No command gets {} any more; deleting it from the keychain failed and is tried again: {e}",
                    answered.request.name
                ),
                None => format!("Deleted {} (request #{id}).", answered.request.name),
            })
        }
        _ => unreachable!("handled by run_secret"),
    }
}

async fn run_set(cwd: &Path, out: &Output, cmd: SetCommand) -> Result<()> {
    match cmd {
        SetCommand::New {
            name,
            intent,
            repos,
            actor,
            thread,
            scope,
            exclusive,
        } => {
            let options = pons_api::SetNewOptions {
                name,
                intent,
                repos,
                actor: actor_or_user(actor)?,
                thread: thread.or_else(pons_core::thread_from_env),
                scope,
                exclusive,
            };
            let created = pons_api::set_new(cwd, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&created, || render_set_created(&created, "Created"))
        }
        SetCommand::Attach { set, repo, lane } => {
            let created = pons_api::set_attach(cwd, &set, &repo, lane.as_deref())
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&created, || render_set_created(&created, "Attached to"))
        }
        SetCommand::Detach { set, repo } => {
            let set = pons_api::set_detach(cwd, &set, &repo).map_err(|e| anyhow!(e))?;
            out.print(&set, || {
                format!(
                    "Detached {repo} from change set {} ({}); its lane is kept",
                    set.name, set.id
                )
            })
        }
        SetCommand::List => {
            let sets = pons_api::set_list().map_err(|e| anyhow!(e))?;
            out.print(&sets, || render_set_list(&sets))
        }
        SetCommand::Status { set } => {
            let view = pons_api::set_status(&set).await.map_err(|e| anyhow!(e))?;
            out.print(&view, || render_set_status(&view))
        }
        SetCommand::Land { set, no_publish } => {
            let options = pons_api::SetLandOptions {
                publish: !no_publish,
            };
            let outcome = pons_api::set_land(&set, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&outcome, || render_set_land(&outcome))?;
            if !outcome.landed {
                std::process::exit(1);
            }
            Ok(())
        }
        SetCommand::Rm { set } => {
            let removed = pons_api::set_remove(&set).map_err(|e| anyhow!(e))?;
            out.print(&removed, || {
                format!(
                    "Forgot change set {}; its lanes are kept",
                    removed["removed"].as_str().unwrap_or("")
                )
            })
        }
    }
}

/// Who is calling a task command: `$PONS_ACTOR` (or --actor) and the lane
/// of the agent calling (`$PONS_LANE`).
fn task_caller(actor: Option<String>) -> Result<pons_api::TaskCaller> {
    let actor = match actor.or_else(|| std::env::var("PONS_ACTOR").ok()) {
        Some(a) if !a.trim().is_empty() => Some(a.parse::<Actor>()?.to_string()),
        _ => None,
    };
    Ok(pons_api::TaskCaller {
        actor,
        from_lane: std::env::var("PONS_LANE").ok(),
    })
}

async fn run_task(cwd: &Path, out: &Output, cmd: TaskCommand) -> Result<()> {
    match cmd {
        TaskCommand::New {
            goal,
            lane,
            steps,
            max_attempts,
            max_agents,
            scope,
            actor,
        } => {
            let options = pons_api::TaskNewOptions {
                goal,
                lane,
                steps,
                max_attempts,
                max_agents,
                scope,
                caller: task_caller(actor)?,
            };
            let task = pons_api::task_new(cwd, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&task, || {
                format!(
                    "Created task {}: {}
  split: pons task split {} -g \"...\"",
                    task.task.id, task.task.goal, task.task.id
                )
            })
        }
        TaskCommand::Split {
            task,
            goals,
            coordinator,
            lane,
            scope,
            steps,
            agent,
            model,
            effort,
            tier,
        } => {
            if lane.is_some() && goals.len() > 1 {
                bail!("--lane names one sub-task's lane; give one --goal with it");
            }
            let options = pons_api::TaskSplitOptions {
                tasks: goals
                    .into_iter()
                    .map(|goal| pons_api::SubTaskSpec {
                        goal,
                        coordinator,
                        lane: lane.clone(),
                        scope: scope.clone(),
                        exclusive: false,
                        steps: steps.clone(),
                    })
                    .collect(),
                agent,
                model,
                effort,
                tier,
                caller: task_caller(None)?,
            };
            let split = pons_api::task_split(cwd, &task, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&split, || {
                let mut text = render_task_tree(std::slice::from_ref(&split.task));
                for w in &split.warnings {
                    text.push_str(&format!("\nwarning: {w}"));
                }
                text
            })
        }
        TaskCommand::Status { task } => {
            let view = pons_api::task_status(cwd, &task)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&view, || render_task_tree(std::slice::from_ref(&view)))
        }
        TaskCommand::Tree => {
            let tree = pons_api::task_tree(cwd).await.map_err(|e| anyhow!(e))?;
            out.print(&tree, || {
                if tree.is_empty() {
                    "No tasks yet. Try `pons task new \"...\"`.".to_owned()
                } else {
                    render_task_tree(&tree)
                }
            })
        }
        TaskCommand::Step {
            task,
            role,
            done,
            fail,
            note,
            agent,
            model,
            effort,
            tier,
        } => {
            let (mark, reason) = match (done, fail) {
                (true, _) => (Some(pons_api::TaskStatus::Done), note),
                (false, Some(why)) => (Some(pons_api::TaskStatus::Failed), Some(why)),
                (false, None) => (None, note),
            };
            let options = pons_api::TaskStepOptions {
                role,
                mark,
                reason,
                agent,
                model,
                effort,
                tier,
                caller: task_caller(None)?,
            };
            let stepped = pons_api::task_step(cwd, &task, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&stepped, || {
                let mut text = match (&stepped.run, &stepped.lane) {
                    (Some(run), Some(lane)) => format!(
                        "Started the {} for task {} in lane {lane} (pid {})",
                        stepped.task.task.step.as_deref().unwrap_or("step"),
                        stepped.task.task.id,
                        run.pid
                    ),
                    _ => format!(
                        "Task {} is {}",
                        stepped.task.task.id,
                        stepped.task.task.status.as_str()
                    ),
                };
                if !stepped.combined.is_empty() {
                    text.push_str(&format!("\n  combined: {}", stepped.combined.join(", ")));
                }
                for w in &stepped.warnings {
                    text.push_str(&format!("\nwarning: {w}"));
                }
                text
            })
        }
        TaskCommand::Retry {
            task,
            reason,
            agent,
            model,
            effort,
        } => {
            let options = pons_api::TaskRetryOptions {
                reason,
                agent,
                model,
                effort,
                caller: task_caller(None)?,
            };
            let retried = pons_api::task_retry(cwd, &task, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&retried, || {
                let mut text = format!(
                    "Task {}: attempt {} in lane {} (the failed lane {} is kept)",
                    retried.task.task.id,
                    retried.task.attempt,
                    retried.run.lane,
                    retried.previous_lane
                );
                for w in &retried.warnings {
                    text.push_str(&format!("\nwarning: {w}"));
                }
                text
            })
        }
        TaskCommand::Land { task, no_publish } => {
            let options = pons_api::TaskLandOptions {
                publish: !no_publish,
                caller: task_caller(None)?,
            };
            let landed = pons_api::task_land(cwd, &task, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&landed, || {
                let mut text = render_set_land(&landed.landing);
                if !landed.removed_lanes.is_empty() {
                    text.push_str(&format!(
                        "\nRemoved the combined sub-task lanes: {}",
                        landed.removed_lanes.join(", ")
                    ));
                }
                text
            })?;
            if !landed.landing.landed {
                std::process::exit(1);
            }
            Ok(())
        }
        TaskCommand::Rm { task, stop } => {
            let options = pons_api::TaskRemoveOptions {
                stop,
                caller: task_caller(None)?,
            };
            let removed = pons_api::task_rm(cwd, &task, &options)
                .await
                .map_err(|e| anyhow!(e))?;
            out.print(&removed, || {
                format!(
                    "Forgot {}; lanes kept: {}",
                    removed.removed.join(", "),
                    if removed.lanes.is_empty() {
                        "none".to_owned()
                    } else {
                        removed.lanes.join(", ")
                    }
                )
            })
        }
    }
}

fn render_task_tree(tasks: &[pons_api::TaskView]) -> String {
    fn walk(task: &pons_api::TaskView, depth: usize, out: &mut Vec<String>) {
        let t = &task.task;
        let mut status = t.status.as_str().to_owned();
        if let Some(step) = &t.step {
            status.push_str(&format!(" ({step})"));
        }
        if task.attempt > 1 {
            status.push_str(&format!(" attempt {}", task.attempt));
        }
        let lane = t
            .combined_lane
            .as_deref()
            .or(t.lane.as_deref())
            .map(|l| format!(" [{l}]"))
            .unwrap_or_default();
        out.push(format!(
            "{}{} {:<11} {}{lane}  {}",
            "  ".repeat(depth),
            t.id,
            t.kind.as_str(),
            status,
            first_line(&t.goal)
        ));
        if let Some(reason) = &t.reason {
            out.push(format!("{}    {reason}", "  ".repeat(depth)));
        }
        for child in &task.tasks {
            walk(child, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    for task in tasks {
        walk(task, 0, &mut out);
    }
    out.join("\n")
}

fn render_set_created(created: &pons_api::SetCreated, verb: &str) -> String {
    let mut text = format!(
        "{verb} change set {} ({}): {}",
        created.set.name, created.set.id, created.set.intent
    );
    for lane in &created.lanes {
        text.push_str(&format!(
            "\n  {:<16} lane {:<16} {}",
            lane.repo_name, lane.lane, lane.path
        ));
    }
    text
}

fn render_set_list(sets: &[pons_core::sets::ChangeSet]) -> String {
    if sets.is_empty() {
        return "No change sets. `pons set new <name> -i <intent> --repo a --repo b` makes one."
            .to_owned();
    }
    sets.iter()
        .map(|s| {
            let status = match s.status {
                pons_core::sets::SetStatus::Open => "open",
                pons_core::sets::SetStatus::Landed => "landed",
            };
            let repos: Vec<&str> = s.members.iter().map(|m| m.repo_name.as_str()).collect();
            format!(
                "{}  {:<16} {:<7} [{}]  {}",
                s.id,
                s.name,
                status,
                repos.join(", "),
                s.intent
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_set_status(view: &pons_api::SetStatusView) -> String {
    let mut text = format!(
        "Change set {} ({}): {}\n",
        view.set.name, view.set.id, view.set.intent
    );
    for m in &view.member_status {
        let mark = if m.ready { "ready" } else { "not ready" };
        text.push_str(&format!(
            "\n{} (lane {}, {}): {mark}\n",
            m.repo_name,
            m.lane,
            m.mode.as_deref().unwrap_or("?")
        ));
        if m.files.is_empty() {
            text.push_str("  no changes\n");
        } else {
            text.push_str(&format!(
                "  {} file(s): {}\n",
                m.files.len(),
                m.files.join(", ")
            ));
        }
        if !m.configured_checks.is_empty() {
            let checks = if m.checks.is_empty() {
                "not run".to_owned()
            } else {
                m.checks.join(", ")
            };
            text.push_str(&format!("  checks: {checks}\n"));
        }
        if !m.protected_files.is_empty() {
            text.push_str(&format!(
                "  protected: {} ({})\n",
                m.protected_files.join(", "),
                if m.approved {
                    "approved"
                } else {
                    "needs approval"
                }
            ));
        }
        for b in &m.blockers {
            text.push_str(&format!("  - {b}\n"));
        }
        if let Some(pr) = &m.pr_url {
            text.push_str(&format!("  pull request: {pr}\n"));
        }
    }
    text.push_str(if view.ready {
        "\nReady to land: `pons set land` lands every repo or none."
    } else {
        "\nNot ready. `pons set land` checks again (and runs the checks) before landing anything."
    });
    text
}

fn render_set_land(outcome: &pons_api::SetLandOutcome) -> String {
    let mut text = if outcome.landed {
        format!(
            "Landed change set {} ({}) in every repo:",
            outcome.name, outcome.id
        )
    } else {
        format!(
            "Change set {} ({}) did not land: {}",
            outcome.name,
            outcome.id,
            outcome.failed.as_deref().unwrap_or("")
        )
    };
    for m in &outcome.members {
        let state = match (&m.land, m.rolled_back, &m.rollback_error) {
            (Some(_), true, _) => "rolled back".to_owned(),
            (Some(l), false, Some(e)) => format!("STILL LANDED as {} ({e})", short(&l.commit_id)),
            (Some(l), false, None) => format!("landed as {}", short(&l.commit_id)),
            (None, _, _) if m.ready => "ready, not landed".to_owned(),
            (None, _, _) => "not ready".to_owned(),
        };
        text.push_str(&format!(
            "\n  {:<16} lane {:<16} {state}",
            m.repo_name, m.lane
        ));
        for b in &m.blockers {
            text.push_str(&format!("\n    - {b}"));
        }
        if let Some(pr) = &m.pr_url {
            text.push_str(&format!("\n    pull request: {pr}"));
        }
        if let Some(e) = &m.publish_error {
            text.push_str(&format!("\n    publish: {e}"));
        }
    }
    text
}

async fn run_issue(cwd: &Path, out: &Output, cmd: IssueCommand) -> Result<()> {
    let issue: Issue = match cmd {
        IssueCommand::New {
            title,
            body,
            labels,
            milestone,
            assignee,
            actor,
        } => {
            call(
                cwd,
                Request::IssueNew {
                    title,
                    body,
                    labels,
                    milestone,
                    assignee,
                    author: actor_or_user(actor)?,
                },
            )
            .await?
        }
        IssueCommand::List {
            state,
            label,
            milestone,
        } => {
            let issues: Vec<Issue> = call(
                cwd,
                Request::IssueList {
                    state: state.filter(),
                    label,
                    milestone,
                },
            )
            .await?;
            return out.print(&issues, || render_issue_list(&issues));
        }
        IssueCommand::Show { issue } => call(cwd, Request::IssueShow { issue }).await?,
        IssueCommand::Edit {
            issue,
            title,
            body,
            add_labels,
            remove_labels,
            milestone,
            assignee,
        } => {
            call(
                cwd,
                Request::IssueEdit {
                    issue,
                    edit: pons_engine::IssueEdit {
                        title,
                        body,
                        add_labels,
                        remove_labels,
                        milestone,
                        assignee,
                        state: None,
                    },
                },
            )
            .await?
        }
        IssueCommand::Comment { issue, body, actor } => {
            call(
                cwd,
                Request::IssueComment {
                    issue,
                    body,
                    author: actor_or_user(actor)?,
                },
            )
            .await?
        }
        IssueCommand::Close {
            issue,
            comment,
            actor,
        } => {
            if let Some(body) = comment {
                let _: Issue = call(
                    cwd,
                    Request::IssueComment {
                        issue: issue.clone(),
                        body,
                        author: actor_or_user(actor)?,
                    },
                )
                .await?;
            }
            set_issue_state(cwd, issue, IssueState::Closed).await?
        }
        IssueCommand::Reopen { issue } => set_issue_state(cwd, issue, IssueState::Open).await?,
        IssueCommand::Sync => {
            let outcome = pons_api::issue_sync(cwd).await.map_err(|e| anyhow!(e))?;
            out.print(&outcome, || render_issue_sync(&outcome))?;
            if !outcome.errors.is_empty() {
                std::process::exit(1);
            }
            return Ok(());
        }
    };
    out.print(&issue, || render_issue(&issue))
}

async fn set_issue_state(cwd: &Path, issue: String, state: IssueState) -> Result<Issue> {
    call(
        cwd,
        Request::IssueEdit {
            issue,
            edit: pons_engine::IssueEdit {
                state: Some(state),
                ..Default::default()
            },
        },
    )
    .await
}

/// After landing a lane linked to an issue, send the landing comment (and
/// close) to GitHub now if possible. Never fails the landing.
async fn report_landed_issue(cwd: &Path, landed: &LandOutcome) {
    let Some(result) = pons_api::sync_landed_issue(cwd, landed).await else {
        return;
    };
    let key = landed.issue.as_ref().map_or("", |i| i.key.as_str());
    match result {
        Ok(s) if s.errors.is_empty() => eprintln!("Issue {key}: updated on GitHub"),
        Ok(s) => eprintln!(
            "Issue {key}: not fully synced ({}); run `pons issue sync` later",
            s.errors.join("; ")
        ),
        Err(e) => eprintln!("Issue {key}: updated locally; run `pons issue sync` to send it ({e})"),
    }
}

/// `--actor` (or $PONS_ACTOR), else human:$USER.
fn actor_or_user(actor: Option<String>) -> Result<String> {
    Ok(match actor {
        Some(a) => a.parse::<Actor>()?.to_string(),
        None => Actor::human(pons_platform::user_name()).to_string(),
    })
}

/// Messages from a run must remain agent-authored: a later decision mark
/// uses this identity as evidence that the owner actually replied.
fn chat_message_actor(actor: Option<String>) -> Result<String> {
    // Run context is sufficient even if its actor was omitted or says human.
    if let Some(own) = pons_api::chat::approvals::run_actor() {
        return Ok(own);
    }
    let env_actor = std::env::var("PONS_ACTOR")
        .ok()
        .filter(|a| !a.trim().is_empty());
    actor_or_user(actor.or(env_actor))
}

fn render_issue_ref(i: &IssueRef) -> String {
    let mut text = format!("{} {}", i.key, i.title);
    if !i.labels.is_empty() {
        text.push_str(&format!("  [{}]", i.labels.join(", ")));
    }
    text
}

fn render_issue_list(issues: &[Issue]) -> String {
    if issues.is_empty() {
        return "No issues. Open one with `pons issue new -t \"...\"`, or pull GitHub's with `pons issue sync`.".to_owned();
    }
    issues
        .iter()
        .map(|i| {
            let mut line = format!("{:<6} {:<6} {}", i.key, i.state.as_str(), i.title);
            if !i.labels.is_empty() {
                line.push_str(&format!("  [{}]", i.labels.join(", ")));
            }
            if let Some(m) = &i.milestone {
                line.push_str(&format!("  ({m})"));
            }
            if i.pending_sync {
                line.push_str("  *");
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_issue(i: &Issue) -> String {
    let mut out = format!("{} {} ({})\n", i.key, i.title, i.state.as_str());
    if let Some(url) = &i.url {
        out.push_str(&format!("  url:       {url}\n"));
    }
    out.push_str(&format!(
        "  author:    {} ({})\n",
        i.author,
        ago(i.created_at)
    ));
    if !i.labels.is_empty() {
        out.push_str(&format!("  labels:    {}\n", i.labels.join(", ")));
    }
    if let Some(m) = &i.milestone {
        out.push_str(&format!("  milestone: {m}\n"));
    }
    if let Some(a) = &i.assignee {
        out.push_str(&format!("  assignee:  {a}\n"));
    }
    if i.pending_sync {
        out.push_str("  (local changes not on GitHub yet: `pons issue sync`)\n");
    }
    if !i.body.is_empty() {
        out.push('\n');
        for line in i.body.lines() {
            out.push_str(&format!("  {line}\n"));
        }
    }
    for c in &i.comments {
        out.push_str(&format!(
            "\n  -- {} ({}){}\n",
            c.author,
            ago(c.created_at),
            if c.url.is_none() { " *" } else { "" }
        ));
        for line in c.body.lines() {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out.trim_end().to_owned()
}

fn render_issue_sync(s: &pons_api::IssueSyncOutcome) -> String {
    let mut out = format!(
        "Synced issues with {}: {} new and {} updated from GitHub, {} created and {} updated on GitHub, {} comments sent",
        s.github_repo,
        s.pulled_new,
        s.pulled_updated,
        s.created.len(),
        s.pushed_updated,
        s.pushed_comments
    );
    for c in &s.created {
        out.push_str(&format!("\n  L{} is now #{} {}", c.id, c.number, c.url));
    }
    for e in &s.errors {
        out.push_str(&format!("\n  failed: {e}"));
    }
    out
}

/// Send a request (to ponsd, or in-process) and decode the reply.
async fn call<T: DeserializeOwned>(cwd: &Path, request: Request) -> Result<T> {
    let value = dispatch(cwd, request).await.map_err(|e| anyhow!(e))?;
    serde_json::from_value(value).context("decoding reply")
}

async fn run_github_app(cwd: &Path, out: &Output, cmd: GithubAppCommand) -> Result<()> {
    let e = |e: String| anyhow!(e);
    match cmd {
        GithubAppCommand::Status => {
            let st = pons_api::github_app_status().map_err(e)?;
            out.print(&st, || render_github_app(&st))
        }
        GithubAppCommand::Installations => {
            let list = tokio::task::spawn_blocking(pons_api::github_app_installations)
                .await?
                .map_err(e)?;
            out.print(&list, || {
                let mut text = String::new();
                if list.installations.is_empty() {
                    text.push_str("Not installed anywhere yet: run `pons github-app install`.\n");
                }
                for i in &list.installations {
                    text.push_str(&format!(
                        "{} ({}, {} repos){}\n",
                        i.account,
                        i.account_type,
                        i.repository_selection,
                        if i.suspended { ", suspended" } else { "" }
                    ));
                    for r in &i.repos {
                        text.push_str(&format!("  {r}\n"));
                    }
                }
                text.push_str("\nRepos here:\n");
                for r in &list.repos {
                    let state = match (&r.github_repo, r.installation) {
                        (None, _) => "no GitHub remote".to_owned(),
                        (Some(g), Some(_)) => format!("{g}: covered"),
                        (Some(g), None) => format!("{g}: not covered (personal token)"),
                    };
                    text.push_str(&format!("  {}  {state}\n", r.name));
                }
                text.trim_end().to_owned()
            })
        }
        GithubAppCommand::Create {
            org,
            name,
            webhook_url,
            no_browser,
        } => {
            let start = pons_api::github_app_create_start(pons_api::GithubAppSetupOptions {
                org,
                name,
                webhook_url,
                host: None,
            })
            .map_err(e)?;
            if no_browser || !open_in_browser(&start.url) {
                eprintln!("Open {} in your browser", start.url);
            } else {
                eprintln!("Opened your browser; press \"Create GitHub App\" on GitHub.");
            }
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let poll = pons_api::github_app_create_poll(&start.setup_id).map_err(e)?;
                match poll.status.as_str() {
                    "pending" => continue,
                    "done" => {
                        let app = poll.app.ok_or_else(|| anyhow!("no app came back"))?;
                        return out.print(&app, || {
                            format!(
                                "Created {} (app {}). Next: `pons github-app install` to choose its repos.",
                                app.name, app.id
                            )
                        });
                    }
                    "expired" => bail!("timed out waiting for GitHub; run it again"),
                    _ => bail!(
                        "creating the app failed: {}",
                        poll.error.unwrap_or_default()
                    ),
                }
            }
        }
        GithubAppCommand::Install { no_browser } => {
            let st = pons_api::github_app_status().map_err(e)?;
            let url = st
                .install_url
                .ok_or_else(|| anyhow!("no GitHub App yet: run `pons github-app create`"))?;
            if no_browser || !open_in_browser(&url) {
                eprintln!("Open {url}");
            }
            out.print(&serde_json::json!({ "install_url": url }), || {
                format!("Install the app at {url}, then check `pons github-app installations`.")
            })
        }
        GithubAppCommand::Remove => {
            let url = pons_api::github_app_remove().map_err(e)?;
            out.print(&serde_json::json!({ "removed": url.is_some(), "settings_url": url }), || {
                match &url {
                    Some(u) => format!(
                        "Removed the app's keys from this machine. Delete it on GitHub too: {u} › Advanced › Delete GitHub App"
                    ),
                    None => "No GitHub App was set up.".into(),
                }
            })
        }
        GithubAppCommand::Webhook { url, off } => {
            let url = if off { None } else { url };
            let app =
                tokio::task::spawn_blocking(move || pons_api::github_app_webhook(url.as_deref()))
                    .await?
                    .map_err(e)?;
            out.print(&app, || match &app.webhook_url {
                Some(u) => format!("GitHub now delivers events to {u}"),
                None => "Webhooks off; Pons polls GitHub for issues.".into(),
            })
        }
        GithubAppCommand::Trust { login } => {
            let app = tokio::task::spawn_blocking(move || pons_api::github_app_trust(&login))
                .await?
                .map_err(e)?;
            out.print(&app, || render_trusted(&app))
        }
        GithubAppCommand::Untrust { login } => {
            let app = pons_api::github_app_untrust(&login).map_err(e)?;
            out.print(&app, || render_trusted(&app))
        }
        GithubAppCommand::PostChecks { commit } => {
            let posted = pons_api::github_app_post_checks(cwd, commit)
                .await
                .map_err(e)?;
            out.print(&posted, || {
                if !posted.covered {
                    format!(
                        "The GitHub App doesn't cover this repo; nothing posted for {}",
                        &posted.commit_id[..posted.commit_id.len().min(8)]
                    )
                } else {
                    format!(
                        "Posted {} check run(s) for {} ({} results)",
                        posted.posted,
                        &posted.commit_id[..posted.commit_id.len().min(8)],
                        posted.results
                    )
                }
            })
        }
    }
}

fn render_trusted(app: &pons_core::github_app::AppConfig) -> String {
    let mut text = match app.owner_type.as_str() {
        "User" => format!("Trusted: {} (owner)", app.owner_login),
        _ => "Trusted:".to_owned(),
    };
    for t in &app.trusted {
        text.push_str(&format!("\n  {} ({})", t.login, t.id));
    }
    text
}

fn render_github_app(st: &pons_core::github_app::AppStatus) -> String {
    let Some(app) = &st.app else {
        return "No Pons GitHub App. Create one with `pons github-app create` (or Settings › GitHub App in the app).".into();
    };
    let yes = |b: bool| if b { "in the keychain" } else { "missing" };
    let mut text = format!(
        "{} (app {}, @{}) owned by {} ({})\n  private key {}, webhook secret {}, client secret {}\n  events: {}{}\n  install: {}",
        app.name,
        app.id,
        app.slug,
        app.owner_login,
        app.owner_type,
        yes(st.secrets.private_key),
        yes(st.secrets.webhook_secret),
        yes(st.secrets.client_secret),
        st.events,
        app.webhook_url
            .as_deref()
            .map(|u| format!(" ({u})"))
            .unwrap_or_default(),
        st.install_url.clone().unwrap_or_default(),
    );
    if !st.trusted_sender {
        text.push_str("\n  nobody's events can re-run checks: add yourself with `pons github-app trust <your login>`");
    }
    for (label, entry) in [
        ("last check runs", &st.activity.last_check_post),
        ("last webhook", &st.activity.last_webhook),
        ("last poll", &st.activity.last_poll),
    ] {
        if let Some(e) = entry {
            text.push_str(&format!("\n  {label}: {}", e.detail));
        }
    }
    text
}

/// Open a URL with the OS's handler; false if that couldn't start.
fn open_in_browser(url: &str) -> bool {
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(windows) {
        // Not `cmd /c start`, which would read `&` in the URL as its own.
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    std::process::Command::new(program)
        .args(args)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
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
    let cwd = pons_platform::paths::canonicalize(cwd).ok()?;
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

/// The run to ask through when a chat or an agent lands with
/// `--allow-secret`: waiving findings is the owner's.
fn waiving_run(
    cwd: &Path,
    allow_secret: &[String],
) -> Result<Option<pons_api::chat::approvals::RunContext>> {
    if allow_secret.is_empty() {
        return Ok(None);
    }
    pons_api::chat::approvals::RunContext::current(cwd).map_err(|e| anyhow!(e))
}

/// Who `pons approve` approves as. An agent's environment ($PONS_ACTOR set
/// to an agent) can't approve, even with an explicit `--actor`.
fn approver(explicit: Option<String>) -> Result<String> {
    if pons_api::chat::approvals::RunVars::from_env().is_some() {
        bail!("chats and agents can't approve; a person runs `pons approve`");
    }
    let env = std::env::var("PONS_ACTOR")
        .ok()
        .filter(|a| !a.trim().is_empty());
    if let Some(env) = &env {
        let actor: Actor = env.parse()?;
        if actor.kind == pons_core::ActorKind::Agent {
            bail!("PONS_ACTOR is {actor}: agents can't approve; a person runs `pons approve`");
        }
    }
    let actor = match explicit.or(env) {
        Some(a) => a.parse::<Actor>()?,
        None => Actor::human(pons_platform::user_name()),
    };
    Ok(actor.to_string())
}

fn render_scope(scope: &pons_core::scope::LaneScope) -> String {
    format!(
        "{}{}",
        scope.globs.join(", "),
        if scope.exclusive { " (exclusive)" } else { "" }
    )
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

/// Where a command was run from: inside a lane (with that lane's directory)
/// or somewhere in the main checkout.
struct Here {
    lane: Option<String>,
    /// The directory repo-relative paths start from.
    base: PathBuf,
}

fn locate(cwd: &Path) -> Result<Here> {
    let cwd = pons_platform::paths::canonicalize(cwd).context("resolving current directory")?;
    for dir in cwd.ancestors() {
        let jj = dir.join(".jj");
        if jj.join(pons_core::LANE_ROOT_POINTER).is_file() {
            return Ok(Here {
                lane: dir.file_name().map(|n| n.to_string_lossy().into_owned()),
                base: dir.to_owned(),
            });
        }
    }
    Ok(Here {
        lane: None,
        base: pons_engine::find_root(&cwd)?,
    })
}

/// `src/a.rs:42` -> (`src/a.rs`, Some(42)).
fn split_line(target: &str) -> (&str, Option<usize>) {
    match target.rsplit_once(':') {
        Some((file, line)) if !file.is_empty() && line.parse::<usize>().is_ok() => {
            (file, line.parse().ok())
        }
        _ => (target, None),
    }
}

/// Turn a path typed relative to `cwd` into one relative to the lane or repo root.
fn repo_relative(here: &Here, cwd: &Path, file: &str) -> Result<String> {
    let cwd = pons_platform::paths::canonicalize(cwd).context("resolving current directory")?;
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    for part in cwd.join(file).components() {
        match part {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::CurDir => {}
            other => parts.push(other.as_os_str().to_owned()),
        }
    }
    let full: PathBuf = parts.iter().collect();
    let rel = full
        .strip_prefix(&here.base)
        .map_err(|_| anyhow!("{} is outside {}", full.display(), here.base.display()))?;
    Ok(pons_platform::paths::to_slash(rel))
}

fn render_landed(landed: &LandOutcome) -> String {
    let mut text = format!(
        "Landed lane {} on {} at {}\n  change {}\n  lane continues with change {}",
        landed.lane,
        landed.trunk,
        short(&landed.commit_id),
        short(&landed.change_id),
        short(&landed.next_change_id)
    );
    if let Some(remote) = &landed.pushed_to {
        text.push_str(&format!("\n  pushed to {remote}"));
    }
    if let Some(err) = &landed.push_error {
        text.push_str(&format!("\n  NOT pushed: {err}"));
    }
    if landed.publish_pending {
        text.push_str("\n  not published yet: `pons publish` opens its pull request");
    }
    if !landed.union_merged.is_empty() {
        text.push_str(&format!(
            "\n  kept both sides in add-only files: {}",
            landed.union_merged.join(", ")
        ));
    }
    if let Some(issue) = &landed.issue {
        text.push_str(&format!(
            "\n  issue {}: commented{}",
            issue.key,
            if issue.state == IssueState::Closed {
                " and closed"
            } else {
                ""
            }
        ));
    }
    text
}

fn render_build_cache(s: &pons_engine::BuildCacheStatus) -> String {
    use pons_api::lane_clean::human_bytes;
    let mut lines = vec![format!(
        "build cache: {} (each part up to {} GB), holding {}",
        if s.enabled { "on" } else { "off" },
        s.max_gb,
        human_bytes(s.bytes)
    )];
    if let Some(why) = &s.blocked {
        lines.push(format!("  nothing is shared now: {why}"));
    }
    if let Some(warning) = &s.warning {
        lines.push(format!("  warning: {warning}"));
    }
    match &s.seed {
        Some(seed) => lines.push(format!(
            "  seed: {} from lane {} ({})",
            human_bytes(s.seed_bytes),
            seed.lane,
            seed.entries
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        None => lines.push("  seed: none yet (kept from the next finished lane)".into()),
    }
    if s.leftover_bytes > 0 {
        lines.push(format!(
            "  left by an interrupted capture: {} (deleted by the next sweep)",
            human_bytes(s.leftover_bytes)
        ));
    }
    let sccache = &s.sccache;
    match (&sccache.path, sccache.used) {
        (Some(path), true) => lines.push(format!(
            "  sccache {} ({path}): used, {}",
            sccache.version.as_deref().unwrap_or("?"),
            human_bytes(sccache.bytes)
        )),
        _ => lines.push(format!(
            "  sccache: not used{}{}",
            sccache
                .reason
                .as_deref()
                .map(|r| format!(": {r}"))
                .unwrap_or_default(),
            if sccache.bytes > 0 {
                format!(" ({} left in its folder)", human_bytes(sccache.bytes))
            } else {
                String::new()
            }
        )),
    }
    lines.push(format!("  folder: {}", s.dir));
    lines.join("\n")
}

fn render_publish_state(l: &pons_engine::UnpublishedLanding) -> String {
    let mut state = match l.state {
        pons_engine::PublishState::Unpublished => "no pull request yet".to_owned(),
        pons_engine::PublishState::ChecksPending => "waiting on CI".to_owned(),
        pons_engine::PublishState::ChecksFailed => "FAILED".to_owned(),
        pons_engine::PublishState::Blocked => "BLOCKED".to_owned(),
        pons_engine::PublishState::Merged => "merged".to_owned(),
    };
    if let Some(pr) = &l.pr {
        state.push_str(&format!(" (#{} {})", pr.number, pr.url));
        if let Some(detail) = &pr.detail {
            state.push_str(&format!("\n      {detail}"));
        }
    }
    state
}

fn render_publish_status(s: &pons_engine::PublishStatus) -> String {
    if s.landings.is_empty() {
        return format!(
            "Nothing to publish: {} has every landing on {}.",
            s.remote.as_deref().unwrap_or("the remote"),
            s.trunk
        );
    }
    let mut out = format!(
        "{} landing(s) to publish, oldest first:\n",
        s.landings.len()
    );
    for l in &s.landings {
        out.push_str(&format!(
            "  {}  [{}] {}\n      {}\n",
            short(&l.commit_id),
            l.lane,
            first_line(&l.intent),
            render_publish_state(l)
        ));
    }
    if s.land_via != pons_core::config::LandVia::Pr {
        out.push_str("(this repo pushes on land; `pons authority --land-via pr` switches to pull requests)\n");
    }
    out.trim_end().to_owned()
}

fn render_publish(o: &pons_api::PublishOutcome) -> String {
    let mut out = String::new();
    for a in &o.actions {
        let what = match a.action.as_str() {
            "opened_pr" => "opened pull request",
            "pushed_branch" => "updated pull request",
            "checks_pending" => "waiting on CI for",
            "checks_failed" => "checks failed on",
            "blocked" => "blocked:",
            "merged" => "squash-merged",
            "closed_pr" => "closed pull request",
            other => other,
        };
        let changes = if a.batch.is_empty() {
            format!("change {}", short(&a.change_id))
        } else {
            format!(
                "{} landings: {}",
                a.batch.len(),
                a.batch
                    .iter()
                    .map(|c| short(c))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        out.push_str(&format!(
            "{what} {} ({changes})\n",
            a.pr_url.as_deref().unwrap_or("")
        ));
    }
    if o.done {
        out.push_str("Everything is published.");
    } else if let Some(failed) = &o.failed {
        out.push_str(&format!("Stopped: {failed}"));
    } else if o.timed_out {
        out.push_str("Gave up waiting on CI; run `pons publish` again later.");
    } else if o.waiting {
        out.push_str("Waiting on CI; run `pons publish` again later, or `pons publish --wait`.");
    }
    if !o.done {
        out.push_str(&format!("\n\n{}", render_publish_status(&o.status)));
    }
    out.trim().to_owned()
}

fn render_remote(s: &pons_engine::RemoteStatus) -> String {
    let who = match s.authority {
        pons_core::config::Authority::Git => "git (the remote is the source of truth)",
        pons_core::config::Authority::Local => {
            "local (Pons is the source of truth; the remote is a mirror)"
        }
    };
    let remote = match (&s.remote, &s.remote_commit_id) {
        (None, _) => "no git remote".to_owned(),
        (Some(r), None) => format!("{r} (no {} there yet)", s.trunk),
        (Some(r), Some(_)) => match (s.ahead, s.behind) {
            (0, 0) => format!("{r}, in sync"),
            (a, 0) => format!("{r}, {a} commit(s) to push"),
            (0, b) => format!("{r}, {b} commit(s) to fetch"),
            (a, b) => format!("{r}, diverged ({a} ahead, {b} behind)"),
        },
    };
    let mut text = format!(
        "authority: {who}\nremote:    {remote}\ntrunk:     {} at {}",
        s.trunk,
        short(&s.trunk_commit_id)
    );
    if s.land_via == pons_core::config::LandVia::Pr {
        text.push_str("\nlanding:   local; `pons publish` sends landings through pull requests");
    }
    text
}

fn render_why(with_runs: &pons_api::WhyRuns, one_line: bool) -> String {
    let why = &with_runs.why;
    if why.hunks.is_empty() {
        return format!("{} is empty in {}", why.path, why.revision);
    }
    let mut out = Vec::new();
    for h in &why.hunks {
        let range = if h.start_line == h.end_line {
            format!("line {}", h.start_line)
        } else {
            format!("lines {}-{}", h.start_line, h.end_line)
        };
        let who = h
            .actor
            .clone()
            .unwrap_or_else(|| format!("{} (git author)", h.author));
        let mut block = format!(
            "{}:{range}  {}\n  why:    {}\n  who:    {who}\n",
            why.path,
            h.source,
            first_line(&h.intent)
        );
        if let Some(thread) = &h.thread {
            block.push_str(&format!("  thread: {thread}\n"));
        }
        let mut change = format!("commit {}", short(&h.commit_id));
        if let Some(id) = &h.change_id {
            change = format!("change {} ({change})", short(id));
        }
        if let Some(lane) = &h.lane {
            change.push_str(&format!(", lane {lane}"));
        }
        block.push_str(&format!("  change: {change}\n"));
        if !h.checks.is_empty() {
            block.push_str(&format!("  checks: {} passed\n", h.checks.join(", ")));
        }
        if let Some(runs) = h.change_id.as_ref().and_then(|id| with_runs.runs.get(id)) {
            block.push_str(&format!("  agents: {}\n", runs.summary()));
        }
        if one_line {
            block.push_str(&format!(
                "  | {}",
                h.lines.first().map(String::as_str).unwrap_or("")
            ));
        } else {
            block.pop();
        }
        out.push(block);
    }
    out.join("\n\n")
}

fn render_review(with_runs: &pons_api::ReviewRuns, with_diff: bool) -> String {
    let r = &with_runs.review;
    let v = &r.view;
    let mut out = format!(
        "Review of lane {}\n\n  intent: {}\n  who:    {}\n",
        v.lane.name,
        if v.lane.intent.is_empty() {
            "(none yet)"
        } else {
            v.lane.intent.trim()
        },
        v.lane.provenance.actor
    );
    if let Some(thread) = &v.lane.provenance.thread {
        out.push_str(&format!("  thread: {thread}\n"));
    }
    if let Some(scope) = &v.scope {
        out.push_str(&format!("  scope:  {}\n", render_scope(scope)));
    }
    if let Some(issue) = &v.issue {
        out.push_str(&format!("  issue:  {}\n", render_issue_ref(issue)));
        if let Some(url) = &issue.url {
            out.push_str(&format!("          {url}\n"));
        }
    }
    if let Some(a) = &r.rules.approval {
        out.push_str(&format!("  approved by {}\n", a.actor));
    }
    if let Some(note) = &v.note {
        out.push_str(&format!(
            "  note:   ({}, {})\n",
            note.actor,
            ago(note.updated_at)
        ));
        for line in note.text.lines() {
            out.push_str(&format!("    {line}\n"));
        }
    }
    if let Some(runs) = &with_runs.runs {
        out.push_str(&format!("  agents: {}\n", runs.summary()));
    }
    out.push_str(&format!(
        "  change: {} on {}{}\n\n",
        short(&v.lane.change_id),
        short(&r.base_commit_id),
        if v.on_trunk_tip {
            " (trunk tip)"
        } else {
            " (behind trunk)"
        }
    ));
    if r.stats.is_empty() {
        out.push_str("  no file changes\n");
    }
    for s in &r.stats {
        let counts = match (s.added, s.deleted) {
            (Some(a), Some(d)) => format!("+{a} -{d}"),
            _ => "binary".to_owned(),
        };
        out.push_str(&format!("  {counts:>12}  {}\n", s.path));
    }
    if !r.configured_checks.is_empty() {
        out.push_str(&format!(
            "\n  checks{}:\n",
            if r.require_checks {
                " (required to land)"
            } else {
                ""
            }
        ));
        for name in &r.configured_checks {
            match r.checks.iter().find(|c| &c.name == name) {
                Some(c) => out.push_str(&format!(
                    "    {:<5} {name}: {}\n",
                    c.status.as_str(),
                    first_line(&c.summary)
                )),
                None => out.push_str(&format!("    ----  {name}: not run on this version\n")),
            }
        }
    }
    if !r.overlaps.is_empty() {
        out.push_str("\n  overlaps (whichever lands second will conflict):\n");
        for o in &r.overlaps {
            out.push_str(&format!(
                "    - lane {}: {}\n",
                o.other(&v.lane.name),
                o.describe_files()
            ));
        }
    }
    out.push('\n');
    if r.ready {
        out.push_str("  READY to land\n");
    } else {
        out.push_str("  NOT READY:\n");
        for b in &r.blockers {
            out.push_str(&format!("    - {b}\n"));
        }
    }
    if with_diff && !r.diff.is_empty() {
        out.push('\n');
        out.push_str(&r.diff);
        if r.diff_truncated {
            out.push_str("\n[diff cut short]\n");
        }
    }
    out.trim_end().to_owned()
}

fn render_test(t: &TestOutcome) -> String {
    let mut out = format!(
        "Checks for lane {} at {}{}:\n",
        t.lane,
        short(&t.commit_id),
        if t.config_source == "lane" {
            " (using the lane's pons.toml)"
        } else {
            ""
        }
    );
    for r in &t.results {
        let mark = match r.status {
            CheckStatus::Pass => "PASS ",
            CheckStatus::Fail => "FAIL ",
            CheckStatus::Error => "ERROR",
        };
        out.push_str(&format!(
            "  {mark} {:<16} {:>6.1}s  {}\n",
            r.name,
            r.duration_ms as f64 / 1000.0,
            first_line(&r.summary)
        ));
        if r.status != CheckStatus::Pass {
            let tail: Vec<&str> = r.output.lines().rev().take(15).collect();
            for line in tail.into_iter().rev() {
                out.push_str(&format!("        | {line}\n"));
            }
        }
    }
    if let Some(routing) = &t.routing {
        out.push_str(&format!("  ({routing})\n"));
    }
    out.push_str(if t.passed {
        "All checks passed."
    } else {
        "Some checks did not pass."
    });
    out
}

fn render_assets(assets: &[pons_core::assets::Asset]) -> String {
    if assets.is_empty() {
        return "No MCP servers, skills or agent instructions found.".to_owned();
    }
    let mut out = String::new();
    let mut scope = "";
    for a in assets {
        if a.scope != scope {
            scope = &a.scope;
            out.push_str(&format!(
                "\n{}\n",
                if scope == "user" {
                    "Your config"
                } else {
                    scope
                }
            ));
        }
        let kind = serde_json::to_value(a.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let library = match a.library.as_deref() {
            Some("same") => "in lib",
            Some("differs") => "differs",
            Some(_) => "-",
            None => "",
        };
        out.push_str(&format!(
            "  {kind:<13} {:<24} {:<7} {library:<8} {}\n",
            a.name,
            a.tool,
            first_line(&a.detail)
        ));
    }
    out.trim().to_owned()
}

fn render_apply(o: &pons_core::library::ApplyOutcome) -> String {
    let mut out = String::new();
    if o.assets.is_empty() {
        out.push_str("This repo inherits nothing. `pons assets inherit profile:<name>` or `pons assets apply --inherit <ref>`.\n");
    }
    if o.changes.is_empty() {
        out.push_str("Up to date: nothing to change.\n");
    } else {
        let verb = if o.dry_run { "Would change" } else { "Changed" };
        out.push_str(&format!("{verb} {} files:\n", o.changes.len()));
        for c in &o.changes {
            out.push_str(&format!("  {:<7} {}\n", c.action, c.path));
            if o.dry_run {
                for line in c.diff.lines().take(200) {
                    out.push_str(&format!("      {line}\n"));
                }
            }
        }
    }
    for c in &o.conflicts {
        out.push_str(&format!("conflict: {c}\n"));
    }
    for w in &o.warnings {
        out.push_str(&format!("warning: {w}\n"));
    }
    if !o.secret_refs.is_empty() {
        out.push_str(&format!(
            "MCP servers read these secrets from the agent's environment: {}. \
             Agents Pons starts get granted secrets injected; otherwise run the agent under `pons secret run`.\n",
            o.secret_refs.join(", ")
        ));
    }
    if !o.missing_secrets.is_empty() {
        out.push_str(&format!(
            "Not stored yet: {} (`pons secret set NAME`).\n",
            o.missing_secrets.join(", ")
        ));
    }
    out.trim_end().to_owned()
}

fn render_drift(reports: &[pons_core::library::DriftReport]) -> String {
    if reports.is_empty() {
        return "No registered repo inherits assets.".to_owned();
    }
    let mut out = String::new();
    for r in reports {
        if !r.drifted {
            out.push_str(&format!("ok       {}\n", r.repo));
            continue;
        }
        out.push_str(&format!("drifted  {}\n", r.repo));
        if let Some(e) = &r.error {
            out.push_str(&format!("  error: {e}\n"));
        }
        for c in &r.changes {
            out.push_str(&format!("  {:<7} {}\n", c.action, c.path));
        }
        for c in &r.conflicts {
            out.push_str(&format!("  conflict: {c}\n"));
        }
    }
    if reports.iter().any(|r| r.drifted) {
        out.push_str("Run `pons assets apply` in a repo to bring it back in line.");
    }
    out.trim_end().to_owned()
}

fn render_profiles(views: &[pons_core::library::ProfileView]) -> String {
    if views.is_empty() {
        return "No profiles. Make one with `pons library profile new <name> -i mcp:<name> ...`."
            .to_owned();
    }
    views
        .iter()
        .map(|v| {
            let mut s = format!("profile:{}", v.name);
            if !v.description.is_empty() {
                s.push_str(&format!("  {}", v.description));
            }
            s.push_str(&format!("\n  includes: {}", v.include.join(", ")));
            match &v.error {
                Some(e) => s.push_str(&format!("\n  error: {e}")),
                None => s.push_str(&format!("\n  expands to: {}", v.resolved.join(", "))),
            }
            s
        })
        .collect::<Vec<_>>()
        .join("\n")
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
            if !v.frozen_edits.is_empty() {
                flags.push("edits under frozen paths");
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
    if let Some(scope) = &v.scope {
        out.push_str(&format!("  scope:  {}\n", render_scope(scope)));
    }
    if let Some(issue) = &v.issue {
        out.push_str(&format!("  issue:  {}\n", render_issue_ref(issue)));
    }
    if let Some(note) = &v.note {
        out.push_str(&format!(
            "  note:   {} ({}, {})\n",
            first_line(&note.text),
            note.actor,
            ago(note.updated_at)
        ));
    }
    if v.has_conflict {
        out.push_str("  CONFLICT: resolve the files marked below, then `pons land`\n");
    }
    if !v.on_trunk_tip {
        out.push_str("  behind trunk: `pons sync` or `pons land` will rebase it\n");
    }
    if let Some(warning) = v.frozen_warning() {
        out.push_str(&format!("  warning: {warning}\n"));
    }
    if let Some(warning) = v.frozen_edits_warning() {
        out.push_str(&format!("  WARNING: {warning}\n"));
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

fn render_log(landings: &[pons_api::LandingRuns]) -> String {
    if landings.is_empty() {
        return "No landings yet.".to_owned();
    }
    landings
        .iter()
        .map(|with_runs| {
            let l = &with_runs.landing;
            let mut line = format!(
                "{}  {}  [{}] {}",
                short(&l.landing.commit_id),
                l.landing.provenance.actor,
                l.landing.lane,
                first_line(&l.landing.intent)
            );
            match (l.publish_state, &l.pr_url) {
                (Some(pons_engine::PublishState::Merged), Some(url)) => {
                    line.push_str(&format!("\n              pr: {url}"));
                }
                (Some(state), url) => line.push_str(&format!(
                    "\n              unpublished: {}{}",
                    state.as_str(),
                    url.as_ref().map(|u| format!(" {u}")).unwrap_or_default()
                )),
                _ => {}
            }
            let l = &l.landing;
            if let Some(thread) = &l.provenance.thread {
                line.push_str(&format!("\n              thread: {thread}"));
            }
            if let Some(runs) = &with_runs.runs {
                line.push_str(&format!("\n              agents: {}", runs.summary()));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_checkpoints(list: &CheckpointList) -> String {
    let mut out = format!(
        "Checkpoints of lane {} (change {}), newest first:\n",
        list.lane,
        short(&list.change_id)
    );
    for c in &list.checkpoints {
        out.push_str(&format!(
            "  {} {:>9}  {:>3} file(s)  {}{}\n",
            short(&c.commit_id),
            ago(c.time),
            c.files.len(),
            c.summary,
            if c.current { "  (current)" } else { "" }
        ));
    }
    out.push_str(&format!(
        "Restore one with `pons undo {} --to <commit>`; `pons undo {}` goes back one state.",
        list.lane, list.lane
    ));
    out
}

fn render_scans(scans: &[ScanOutcome]) -> String {
    if scans.is_empty() {
        return "No lanes to scan.".to_owned();
    }
    let mut out = Vec::new();
    for s in scans {
        if s.findings.is_empty() {
            out.push(format!("lane {}: no likely secrets in added lines", s.lane));
            continue;
        }
        let mut block = format!(
            "lane {}: {} likely secret(s) in added lines",
            s.lane,
            s.findings.len()
        );
        for f in &s.findings {
            block.push_str(&format!(
                "\n  {}:{}  {} ({})",
                f.path, f.line, f.kind, f.redacted
            ));
        }
        block.push_str(&format!(
            "\n  remove them, or waive false positives: pons land {} --allow-secret <file:line>",
            s.lane
        ));
        out.push(block);
    }
    for s in scans.iter().filter(|s| !s.allowed.is_empty()) {
        out.push(format!(
            "lane {}: {} finding(s) allowed by [secrets] allow in pons.toml",
            s.lane,
            s.allowed.len()
        ));
    }
    out.join("\n")
}

fn render_note(n: &HandoffNote) -> String {
    format!(
        "Handoff note for lane {} ({}, {}):\n{}",
        n.lane,
        n.actor,
        ago(n.updated_at),
        n.text
    )
}

fn render_queue(queue: &[QueueEntry]) -> String {
    if queue.is_empty() {
        return "The landing queue is empty. Add lanes with `pons queue add <lane>...`.".to_owned();
    }
    queue
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let mut line = format!("{:>3}. {:<20} {}", i + 1, e.lane, e.status.as_str());
            if e.status == QueueStatus::Failed
                && let Some(reason) = &e.reason
            {
                line.push_str(&format!(": {}", first_line(reason)));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_queue_run(run: &pons_api::QueueRun) -> String {
    if run.results.is_empty() {
        return "Nothing queued to land.".to_owned();
    }
    let mut out: Vec<String> = run
        .results
        .iter()
        .map(|r| match (&r.commit_id, &r.reason) {
            (Some(commit), _) if r.landed => format!("  LANDED  {:<20} {}", r.lane, short(commit)),
            (_, reason) => format!(
                "  FAILED  {:<20} {}",
                r.lane,
                first_line(reason.as_deref().unwrap_or("unknown error"))
            ),
        })
        .collect();
    let landed = run.results.iter().filter(|r| r.landed).count();
    out.insert(
        0,
        format!("Landed {landed} of {} queued lane(s):", run.results.len()),
    );
    if run.queue.iter().any(|e| e.status == QueueStatus::Failed) {
        out.push("Failed lanes stay queued; fix them and `pons queue add <lane>` to retry.".into());
    }
    out.join("\n")
}

/// "5m ago" from Unix seconds.
fn ago(time: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let secs = (now - time).max(0);
    match secs {
        0..60 => format!("{secs}s ago"),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

fn render_overlaps(overlaps: &[pons_engine::LaneOverlap]) -> String {
    if overlaps.is_empty() {
        return "No open lanes change the same lines.".to_owned();
    }
    let mut out =
        String::from("Lanes that change the same lines (whichever lands second will conflict):\n");
    for o in overlaps {
        out.push_str(&format!(
            "  {} and {}: {}\n",
            o.lanes[0],
            o.lanes[1],
            o.describe_files()
        ));
    }
    out.push_str("\nCoordinate, or land one and sync the other (`pons land <lane> --fix` hands a conflict to an agent).");
    out
}

fn render_conflicts(c: &pons_engine::ConflictContext) -> String {
    if c.files.is_empty() && c.other.is_empty() {
        return format!("Lane {} has no conflicts.", c.lane);
    }
    let mut out = format!(
        "Lane {} conflicts with trunk {}\n  intent: {}\n",
        c.lane,
        short(&c.trunk_commit_id),
        if c.intent.trim().is_empty() {
            "(none yet)"
        } else {
            first_line(c.intent.trim())
        }
    );
    let indent = |text: &str, mark: &str| -> String {
        text.lines()
            .map(|l| format!("      {mark} {l}\n"))
            .collect::<String>()
    };
    for file in &c.files {
        out.push_str(&format!("\n  {}\n", file.path));
        for change in &file.trunk_changes {
            out.push_str(&format!(
                "    trunk side: {}{} ({})\n",
                change
                    .lane
                    .as_ref()
                    .map(|l| format!("lane {l}: "))
                    .unwrap_or_default(),
                first_line(&change.intent),
                short(&change.commit_id)
            ));
        }
        for (i, hunk) in file.hunks.iter().enumerate() {
            out.push_str(&format!("    conflict {}:\n", i + 1));
            out.push_str("      base:\n");
            out.push_str(&indent(&hunk.base, "|"));
            out.push_str("      trunk:\n");
            out.push_str(&indent(&hunk.trunk, "|"));
            out.push_str("      this lane:\n");
            out.push_str(&indent(&hunk.lane, "|"));
        }
    }
    if !c.other.is_empty() {
        out.push_str(&format!("\n  also conflicted: {}\n", c.other.join(", ")));
    }
    out.push_str(&format!(
        "\nResolve the <<<<<<< ======= >>>>>>> markers in {} and land again, or `pons conflicts {} --fix` for an agent.",
        c.lane_path, c.lane
    ));
    out
}

fn render_fix(fix: &pons_api::FixStart) -> String {
    match (&fix.fix, &fix.fix_skipped) {
        (Some(run), _) => format!(
            "\n\nStarted a fixer ({}) in lane {} (pid {})\n  watch:  pons agent log {}\n  then:   pons review {} and land when it's right",
            run.agent, run.lane, run.pid, run.lane, run.lane
        ),
        (None, Some(why)) => format!("\n\nNo fixer started: {why}"),
        (None, None) => String::new(),
    }
}

fn render_cost(report: &pons_api::CostReport) -> String {
    if report.runs.is_empty() {
        return "No finished agent runs recorded yet.".to_owned();
    }
    let row = |g: &pons_api::CostGroup| {
        let cost = match g.totals.cost_usd {
            Some(c) => format!("~${c:.2}"),
            None => "-".to_owned(),
        };
        format!(
            "  {:<28} {:>9} {:>8} tokens {:>8} {:>3} run(s)",
            g.key,
            cost,
            pons_core::runs::human_count(g.totals.total_tokens),
            pons_core::runs::human_duration(g.totals.duration_ms),
            g.totals.runs
        )
    };
    let mut out =
        String::from("Estimated API-equivalent cost (~$), tokens and time.\n\nBy lane:\n");
    for g in &report.by_lane {
        out.push_str(&row(g));
        out.push('\n');
    }
    out.push_str("\nBy agent and model:\n");
    for g in &report.by_agent {
        out.push_str(&row(g));
        out.push('\n');
    }
    out.push_str(&format!("\nTotal: {}", report.total.summary()));
    out.push_str(
        "\n\n~$ estimates usage at API prices. Subscription billing may differ. Pons strips ANTHROPIC_API_KEY from agent runs unless PONS_ALLOW_API_BILLING=1.",
    );
    if report.total.runs_without_cost > 0 {
        out.push_str("\n(+ means some runs reported tokens but no cost, e.g. Codex)");
    }
    out
}

fn render_ask(a: &pons_api::AskOutcome) -> String {
    let c = &a.context;
    let mut out = String::new();
    if let Some(answer) = &a.answer {
        out.push_str(answer.trim());
        out.push_str("\n\n");
        if !a.cited_change_ids.is_empty() {
            out.push_str(&format!(
                "cited: {}\n",
                a.cited_change_ids
                    .iter()
                    .map(|id| short(id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(cost) = a.usage.as_ref().and_then(|u| u.cost_usd) {
            out.push_str(&format!("est. API cost: ${cost:.2}\n"));
        }
        return out.trim_end().to_owned();
    }
    out.push_str(&format!(
        "Context for {:?} in {} (keywords: {})\n",
        c.question,
        c.revision,
        c.keywords.join(", ")
    ));
    for f in &c.files {
        out.push_str(&format!("\n  {} (score {})\n", f.path, f.score));
        for m in f.matches.iter().take(3) {
            out.push_str(&format!("    {:>5}: {}\n", m.line, m.text));
        }
    }
    if !c.changes.is_empty() {
        out.push_str("\nChanges:\n");
        for ch in &c.changes {
            let id = ch.change_id.as_deref().unwrap_or(&ch.commit_id);
            out.push_str(&format!(
                "  {}  {}  {}\n      at {}\n",
                short(id),
                ch.actor.as_deref().unwrap_or("?"),
                first_line(&ch.intent),
                ch.locations.join(", ")
            ));
        }
    }
    out.trim_end().to_owned()
}

fn render_agent_options(o: &pons_api::AgentOptions) -> String {
    let s = &o.settings;
    let opt = |v: &Option<String>| v.clone().unwrap_or_else(|| "CLI default".to_owned());
    let mut out = String::new();
    for (name, sub) in &s.subscriptions {
        let st = o.status.iter().find(|st| &st.name == name);
        let state = match st {
            None => String::new(),
            Some(st) if !st.installed => "not installed".to_owned(),
            Some(st) => {
                let mut parts = vec![match st.signed_in {
                    Some(true) => format!(
                        "signed in{}",
                        st.auth
                            .as_ref()
                            .map(|a| format!(" ({a})"))
                            .unwrap_or_default()
                    ),
                    Some(false) => "not signed in".to_owned(),
                    None => "installed".to_owned(),
                }];
                if let Some(p) = &st.plan {
                    parts.push(format!("plan {p}"));
                }
                parts.push(format!("{} running", st.running));
                if st.limited {
                    parts.push("recently rate-limited".to_owned());
                }
                parts.join(", ")
            }
        };
        out.push_str(&format!(
            "{name}: {} — {state}\n  roles: {}\n  models: {}\n  default: {}, {} effort{}\n",
            if sub.enabled { "enabled" } else { "disabled" },
            sub.roles.join(", "),
            if sub.models.is_empty() {
                "any".to_owned()
            } else {
                sub.models.join(", ")
            },
            opt(&sub.default_model),
            opt(&sub.default_effort),
            if sub.max_concurrent > 0 {
                format!(", max {} at once", sub.max_concurrent)
            } else {
                String::new()
            }
        ));
    }
    out.push_str(&format!(
        "orchestrator (main chat): {} {}, {} effort\n",
        s.orchestrator.subscription,
        opt(&s.orchestrator.model),
        opt(&s.orchestrator.effort)
    ));
    out.push_str(&format!(
        "sandbox: {}\n",
        match (s.sandbox, o.sandbox_supported) {
            (true, true) => "on: agents' runs start in a sandbox",
            (true, false) => "on, but agents can only run in a sandbox on macOS",
            (false, _) => "off",
        }
    ));
    out.push_str(&if s.soft_cap > 0 {
        format!(
            "soft cap: {} running agents ({}); {} running now\n",
            s.soft_cap, s.soft_cap_mode, o.running
        )
    } else {
        format!("soft cap: off; {} running now\n", o.running)
    });
    if s.presets.is_empty() {
        out.push_str("presets: none\n");
    } else {
        out.push_str("presets:\n");
        for (name, p) in &s.presets {
            out.push_str(&format!(
                "  {name}: {} {} {}{}\n",
                p.subscription.as_deref().unwrap_or("any"),
                p.model.as_deref().unwrap_or("default model"),
                p.effort.as_deref().unwrap_or("default effort"),
                p.description
                    .as_ref()
                    .map(|d| format!(" — {d}"))
                    .unwrap_or_default()
            ));
        }
    }
    out.push_str(&format!("file: {}", o.global_file));
    if let Some(f) = &o.repo_file {
        out.push_str(&format!(" (repo override: {f})"));
    }
    out
}

fn render_notify(kinds: &[pons_core::notify::KindSetting]) -> String {
    kinds
        .iter()
        .map(|k| {
            format!(
                "{:<4} {:<16} {}",
                if k.enabled { "on" } else { "off" },
                k.kind.as_str(),
                k.description
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `--attach` paths as attachments (absolute, so `ponsd` finds them).
fn attachment_inputs(cwd: &Path, paths: &[PathBuf]) -> Vec<pons_api::AttachmentInput> {
    paths
        .iter()
        .map(|p| pons_api::AttachmentInput {
            path: Some(cwd.join(p).to_string_lossy().into_owned()),
            ..Default::default()
        })
        .collect()
}

fn preview_state(p: &pons_api::Preview) -> String {
    match (p.running, p.exit_code) {
        (true, _) if p.ready => "running".to_owned(),
        (true, _) => "starting".to_owned(),
        (false, Some(c)) => format!("exit {c}"),
        (false, None) => "stopped".to_owned(),
    }
}

/// `on`/`off` (or `true`/`false`) for a switch flag.
fn parse_on_off(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" => Ok(true),
        "off" | "false" | "no" => Ok(false),
        other => Err(format!("{other:?}: use on or off")),
    }
}

fn chat_cost(cost: f64, unknown: u64) -> String {
    match (cost > 0.0, unknown > 0) {
        (false, true) => "unknown".into(),
        (true, true) => format!("est. ${cost:.2} + unknown"),
        (_, false) => format!("est. ${cost:.2} at API prices; not billed on a subscription"),
    }
}

async fn chat_command(cwd: &Path, out: &Output, command: ChatCommand) -> Result<()> {
    match command {
        ChatCommand::Send {
            subscription,
            message,
            wait,
            model,
            effort,
            attach,
            actor,
        } => {
            let from = chat_message_actor(actor)?;
            let sent: pons_api::ChatSent = call(
                cwd,
                Request::ChatSend {
                    subscription,
                    text: message,
                    from: Some(from),
                    model,
                    effort,
                    attachments: attachment_inputs(cwd, &attach),
                    general_relay: false,
                },
            )
            .await?;
            if !wait {
                return out.print(&sent, || {
                    if sent.queued && sent.status.live && sent.status.running {
                        format!(
                            "Sent (message {}); the running turn sees it at its next step (until then: pons chat unsend {}).\n  watch: pons chat log -f",
                            sent.id, sent.id
                        )
                    } else if sent.queued {
                        format!(
                            "Queued (message {}); it runs after the current turn.\n  watch: pons chat log -f",
                            sent.id
                        )
                    } else {
                        format!("Sent (message {}).\n  watch: pons chat log -f", sent.id)
                    }
                });
            }
            let (entries, failed) = follow_chat(cwd, out, sent.id - 1, Some(sent.id)).await?;
            if out.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "id": sent.id,
                        "entries": entries,
                    }))?
                );
            }
            match failed {
                Some(error) => bail!("the turn failed: {error}"),
                None => Ok(()),
            }
        }
        ChatCommand::Log {
            since,
            limit,
            follow,
        } => {
            let log: pons_api::ChatLog = call(
                cwd,
                Request::ChatLog {
                    since,
                    limit: Some(limit),
                    wait_ms: None,
                    decisions_rev: None,
                },
            )
            .await?;
            if !follow {
                return out.print(&log, || {
                    let text = render_chat(&log.entries);
                    if text.is_empty() {
                        "The chat is empty. Try `pons chat send \"...\"`.".to_owned()
                    } else {
                        text
                    }
                });
            }
            print_chat(out, &log.entries);
            let last = log.status.last_seq.max(since.unwrap_or(0));
            follow_chat(cwd, out, last, None).await.map(|_| ())
        }
        ChatCommand::Threads(args) => {
            let view: serde_json::Value = call(cwd, args.request()?).await?;
            out.print(&view, || {
                serde_json::to_string_pretty(&view).unwrap_or_default()
            })
        }
        ChatCommand::Open { limit } => {
            let opened: pons_api::ChatOpened =
                call(cwd, Request::ChatOpen { limit: Some(limit) }).await?;
            out.print(&opened, || {
                let text = render_chat(&opened.entries);
                if opened.status.history_only {
                    return if text.is_empty() {
                        "No earlier messages. Use pons chat threads to start a conversation.".to_owned()
                    } else {
                        text
                    };
                }
                let head = format!(
                    "{} session {}.",
                    if opened.created { "Started" } else { "Opened" },
                    opened.status.session
                );
                if text.is_empty() {
                    format!(
                        "{head} The agent starts when you send the first message: `pons chat send \"...\"`."
                    )
                } else {
                    format!("{head}\n{text}")
                }
            })
        }
        ChatCommand::Status => {
            let status: pons_api::ChatStatus = call(cwd, Request::ChatStatus).await?;
            out.print(&status, || {
                let state = match status.turn {
                    Some(t) => format!("running turn {t}"),
                    None => "idle".to_owned(),
                };
                format!(
                    "{state}{}, {} queued\n  session: {} ({})\n  context: {}\n  model:   {}\n  mode:    {}\n  turns:   {} ({} tokens, cost: {})",
                    if status.ending { ", ending the session" } else { "" },
                    status.queued,
                    status.session,
                    status.session_id.as_deref().unwrap_or("not started"),
                    context_line(&status),
                    status.model.as_deref().unwrap_or(if status.backend == pons_api::chat::ChatBackend::Codex { "GPT via Codex" } else { "(Claude Code's default)" }),
                    pons_api::chat::approval_mode_label(status.approval_mode),
                    status.turns,
                    pons_core::runs::human_count(status.total_tokens),
                    chat_cost(status.cost_usd, status.cost_unknown_turns.max(u64::from(status.backend == pons_api::chat::ChatBackend::Codex))),
                ) + &background_lines(&status)
            })
        }
        ChatCommand::Stop {
            clear_queue,
            background,
        } => {
            let status: pons_api::ChatStatus = call(
                cwd,
                Request::ChatStop {
                    clear_queue,
                    background,
                },
            )
            .await?;
            out.print(&status, || match status.queued {
                0 => "Stopped.".to_owned(),
                n => format!("Stopped; {n} queued message(s) run next."),
            })
        }
        ChatCommand::Unsend { id, actor } => {
            let by = actor_or_user(actor.or_else(|| std::env::var("PONS_ACTOR").ok()))?;
            let unsent: pons_api::ChatUnsent =
                call(cwd, Request::ChatUnsend { id, by: Some(by) }).await?;
            out.print(&unsent, || {
                format!("Unsent message {}; the chat won't see it.", unsent.id)
            })
        }
        ChatCommand::Attachment {
            message,
            index,
            full,
            max,
            out: file,
        } => {
            let data: pons_api::chat::attachments::AttachmentData = call(
                cwd,
                Request::ChatAttachment {
                    message,
                    index,
                    full,
                    max,
                },
            )
            .await?;
            if let Some(file) = &file {
                let bytes = pons_api::chat::attachments::base64_decode(&data.data)
                    .ok_or_else(|| anyhow::anyhow!("the attachment's data isn't base64"))?;
                std::fs::write(file, bytes)
                    .map_err(|e| anyhow::anyhow!("writing {}: {e}", file.display()))?;
            }
            out.print(&data, || {
                let kind = if data.full { "file" } else { "thumbnail" };
                let dims = match (data.width, data.height) {
                    (Some(w), Some(h)) => format!(", {w}x{h}"),
                    _ => String::new(),
                };
                let bytes = data.data.len() / 4 * 3;
                let mut text = format!(
                    "{} (message {} #{}): {kind}, {}{dims}, ~{bytes} bytes (stored: {}, {} bytes)",
                    data.name, data.message, data.index, data.mime, data.stored_mime, data.size
                );
                match &file {
                    Some(file) => text.push_str(&format!("\nwrote {}", file.display())),
                    None => text.push_str("\n  save it: --out <file>; base64: --json"),
                }
                text
            })
        }
        ChatCommand::Reset => {
            let status: pons_api::ChatStatus = call(cwd, Request::ChatReset).await?;
            out.print(&status, || "Started a new chat session.".to_owned())
        }
        ChatCommand::Events {
            on,
            off,
            enable,
            disable,
            failures,
            failure_every,
            risky_add,
            risky_remove,
        } => {
            let on = match (on, off) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            let settings: pons_api::chat::events::ChatEventSettings = call(
                cwd,
                Request::ChatEvents {
                    on,
                    enable,
                    disable,
                    failures,
                    failure_every_secs: failure_every,
                    risky_add,
                    risky_remove,
                },
            )
            .await?;
            out.print(&settings, || {
                let mut text = format!(
                    "Pons events {} the main chat.",
                    if settings.enabled {
                        "wake"
                    } else {
                        "are off for"
                    }
                );
                for k in &settings.kinds {
                    text.push_str(&format!(
                        "\n  {} {:<16} {}",
                        if k.enabled { "on " } else { "off" },
                        k.kind.as_str(),
                        k.description
                    ));
                }
                let f = &settings.failures;
                if f.enabled {
                    text.push_str(&format!(
                        "\nFailure alerts are on: at most one every {}s (all watched chats together), \
risky commands always ({}).",
                        f.every_secs,
                        f.risky.join(", ")
                    ));
                } else {
                    text.push_str("\nFailure alerts are off.");
                }
                text
            })
        }
        ChatCommand::End { wait } => {
            let ended: pons_api::ChatEnded = call(cwd, Request::ChatEnd).await?;
            let Some(id) = ended.id.filter(|_| wait) else {
                return out.print(&ended, || match (&ended.archived, ended.id) {
                    (Some(s), _) => format!(
                        "Nothing to settle; archived session {} and started session {}.",
                        s.id, ended.status.session
                    ),
                    (None, Some(_)) => format!(
                        "Ending session {}: a final turn settles its lanes and writes a summary, then it's archived.\n  watch: pons chat log -f",
                        ended.status.session
                    ),
                    (None, None) => "Ended.".to_owned(),
                });
            };
            let (entries, failed) = follow_chat(cwd, out, id - 1, Some(id)).await?;
            if out.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "id": id,
                        "entries": entries,
                    }))?
                );
            }
            match failed {
                Some(error) => bail!("the settle turn failed: {error}"),
                None => Ok(()),
            }
        }
        ChatCommand::HandoffEnd => {
            let status: pons_api::ChatStatus = call(cwd, Request::ChatHandoffEnd).await?;
            out.print(&status, || format!("Session {} will be archived after this turn finishes, with its final answer as the summary.", status.session))
        }
        ChatCommand::Sessions => {
            let sessions: Vec<pons_api::ChatSession> = call(cwd, Request::ChatSessions).await?;
            out.print(&sessions, || {
                sessions
                    .iter()
                    .map(|s| {
                        let how = match (s.current, s.ended_by.as_deref()) {
                            (true, _) => "current".to_owned(),
                            (false, Some(by)) => {
                                format!("{by} {}", ago(s.ended_at.unwrap_or(0) / 1000))
                            }
                            (false, None) => "archived".to_owned(),
                        };
                        let mut line = format!(
                            "{:>4}  {:<16} {:>3} turn(s)  cost: {}  started {}",
                            s.id,
                            how,
                            s.turns,
                            chat_cost(
                                s.cost_usd,
                                s.cost_unknown_turns.max(u64::from(
                                    s.backend == pons_api::chat::ChatBackend::Codex
                                ))
                            ),
                            ago(s.started_at / 1000)
                        );
                        if !s.lanes.is_empty() {
                            line.push_str(&format!("\n      lanes: {}", s.lanes.join(", ")));
                        }
                        if let Some(summary) = &s.summary {
                            line.push_str(&format!("\n      {}", first_line(summary.trim())));
                        }
                        line
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        ChatCommand::Show { id } => {
            let view: pons_api::ChatSessionView = call(cwd, Request::ChatShow { id }).await?;
            out.print(&view, || {
                let s = &view.session;
                let mut text = format!(
                    "Session {}{} ({} turn(s), cost: {})\n",
                    s.id,
                    if s.current { " (current)" } else { "" },
                    s.turns,
                    chat_cost(
                        s.cost_usd,
                        s.cost_unknown_turns
                            .max(u64::from(s.backend == pons_api::chat::ChatBackend::Codex))
                    )
                );
                if !s.lanes.is_empty() {
                    text.push_str(&format!("lanes: {}\n", s.lanes.join(", ")));
                }
                if let Some(summary) = &s.summary {
                    text.push_str(&format!("\nSummary:\n{}\n", summary.trim()));
                }
                let log = render_chat(&view.entries);
                if !log.is_empty() {
                    text.push_str(&format!("\n{log}"));
                }
                text.trim_end().to_owned()
            })
        }
        ChatCommand::Delete { id } => {
            let session: pons_api::ChatSession = call(cwd, Request::ChatDelete { id }).await?;
            out.print(&session, || format!("Deleted chat session {}.", session.id))
        }
        ChatCommand::Briefing => {
            let briefing: pons_api::ChatBriefing = call(cwd, Request::ChatBriefing).await?;
            out.print(&briefing, || briefing.text.trim_end().to_owned())
        }
        ChatCommand::Approvals { all } => {
            let approvals: Vec<pons_api::Approval> =
                call(cwd, Request::ChatApprovals { all }).await?;
            out.print(&approvals, || {
                if approvals.is_empty() {
                    return "No approvals waiting.".to_owned();
                }
                approvals
                    .iter()
                    .map(|a| {
                        let who = match (a.requester.as_str(), &a.lane) {
                            ("agent", Some(lane)) => format!("agent in {lane}"),
                            _ => "main chat".to_owned(),
                        };
                        let state = match a.status {
                            pons_api::ApprovalStatus::Pending
                                if a.category == pons_api::chat::approvals::QUESTION =>
                            {
                                format!("waiting: pons chat reply {} --pick N=<answer>", a.id)
                            }
                            pons_api::ApprovalStatus::Pending => {
                                format!("waiting: pons chat answer {} allow|deny", a.id)
                            }
                            other => format!(
                                "{}{}",
                                serde_json::to_value(other)
                                    .ok()
                                    .and_then(|v| v.as_str().map(str::to_owned))
                                    .unwrap_or_default(),
                                a.answered_by
                                    .as_deref()
                                    .map(|b| format!(" by {b}"))
                                    .unwrap_or_default()
                            ),
                        };
                        format!("{}  {who}: {}\n    {state}", a.id, a.summary)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        ChatCommand::Answer {
            id,
            answer,
            always,
            message,
        } => {
            refuse_answer_in_runs()?;
            let allow = answer == "allow";
            let by = std::env::var("PONS_ACTOR")
                .ok()
                .filter(|a| !a.trim().is_empty());
            let approval: pons_api::Approval = call(
                cwd,
                Request::ChatAnswer {
                    answer: pons_api::ApprovalAnswer {
                        id,
                        allow,
                        always,
                        message,
                        by,
                        answers: None,
                        asked_at: None,
                    },
                },
            )
            .await?;
            out.print(&approval, || {
                format!(
                    "{} approval {}: {}{}",
                    if allow { "Allowed" } else { "Denied" },
                    approval.id,
                    approval.summary,
                    if approval.always {
                        format!(" (and {} from now on)", approval.tool)
                    } else {
                        String::new()
                    }
                )
            })
        }
        ChatCommand::Mode { mode } => {
            let status: pons_api::ChatStatus = match mode {
                None => call(cwd, Request::ChatStatus).await?,
                Some(mode) => {
                    pons_api::chat::approvals::refuse_owner_only_in_runs("the approval mode")
                        .map_err(|e| anyhow!(e))?;
                    call(cwd, Request::ChatMode { mode, by: None }).await?
                }
            };
            out.print(&status, || {
                format!(
                    "Approval mode: {}{}",
                    pons_api::chat::approval_mode_label(status.approval_mode),
                    if status.approval_mode_chosen.is_none() {
                        " (the default; `pons agent config set approval_mode ...` changes it)"
                    } else {
                        ""
                    }
                )
            })
        }
        ChatCommand::Reply {
            id,
            picks,
            dismiss,
            message,
        } => {
            refuse_answer_in_runs()?;
            if !dismiss && picks.is_empty() {
                anyhow::bail!("give an answer per question with --pick N=<answer>, or --dismiss");
            }
            let mut answers = std::collections::BTreeMap::new();
            for pick in &picks {
                let Some((q, a)) = pick.split_once('=') else {
                    anyhow::bail!("--pick takes <question>=<answer>, not {pick:?}");
                };
                answers.insert(q.trim().to_owned(), a.trim().to_owned());
            }
            let by = std::env::var("PONS_ACTOR")
                .ok()
                .filter(|a| !a.trim().is_empty());
            let approval: pons_api::Approval = call(
                cwd,
                Request::ChatAnswer {
                    answer: pons_api::ApprovalAnswer {
                        id,
                        allow: !dismiss,
                        always: false,
                        message,
                        by,
                        answers: (!dismiss).then_some(answers),
                        asked_at: None,
                    },
                },
            )
            .await?;
            out.print(&approval, || {
                if dismiss {
                    format!("Dismissed question {}: {}", approval.id, approval.summary)
                } else {
                    let mut text = format!("Answered question {}", approval.id);
                    for (q, a) in approval.answers.iter().flatten() {
                        text.push_str(&format!("\n  {q} -> {a}"));
                    }
                    text
                }
            })
        }
        ChatCommand::Decisions { all } => {
            let decisions: Vec<Decision> = call(cwd, Request::ChatDecisions { all }).await?;
            out.print(&decisions, || match decisions.as_slice() {
                [] => "No decisions waiting.".to_owned(),
                list => list
                    .iter()
                    .map(decisions::render)
                    .collect::<Vec<_>>()
                    .join("\n"),
            })
        }
        ChatCommand::Decision(command) => decision(command, cwd, out).await,
        ChatCommand::Task(ChatTaskCommand::Stop { id }) => {
            pons_api::chat::approvals::refuse_owner_only_in_runs("stopping the chat's commands")
                .map_err(|e| anyhow!(e))?;
            // An agent's shell ($PONS_ACTOR) is refused: it's a person's.
            let by = std::env::var("PONS_ACTOR")
                .ok()
                .filter(|a| !a.trim().is_empty())
                .map(Ok)
                .unwrap_or_else(|| actor_or_user(None))?;
            let stopped: pons_api::chat::tasks::StoppedTask =
                call(cwd, Request::ChatTaskStop { id, by: Some(by) }).await?;
            out.print(&stopped, || {
                let what = pons_api::chat::tasks::label(&stopped.task);
                if stopped.already {
                    format!("Already stopping {}: {what}", stopped.task.id)
                } else {
                    format!("Stopping {}: {what}", stopped.task.id)
                }
            })
        }
        ChatCommand::Hook(ChatHookCommand::Bash) => {
            pons_api::chat::bash_hook::run_stdio();
            Ok(())
        }
        ChatCommand::Worker => {
            let root = match pons_api::chat::general::resolve(cwd) {
                Some(general) => general,
                None => pons_engine::find_root(cwd)?,
            };
            tokio::task::spawn_blocking(move || pons_api::chat::drain(&root, &|_| {}))
                .await?
                .map_err(|e| anyhow!(e))
        }
        ChatCommand::Run {
            command,
            lane,
            detach,
        } => chat_run(cwd, out, command.join(" "), lane, detach).await,
        ChatCommand::RunStop { id, lane } => {
            let cmd: pons_api::chat::shell::ShellCommand =
                call(cwd, Request::ChatRunStop { id, lane }).await?;
            out.print(&cmd, || {
                if cmd.stopped {
                    format!("Stopped command {id}.")
                } else {
                    format!("Command {id} had already ended.")
                }
            })
        }
        ChatCommand::RunOutput { id, lane } => {
            let output: pons_api::chat::shell::ShellOutput = call(
                cwd,
                Request::ChatRunOutput {
                    id,
                    lane,
                    offset: None,
                },
            )
            .await?;
            out.print(&output, || {
                let mut text = String::new();
                if output.truncated {
                    text.push_str("… (earlier output cut)\n");
                }
                text.push_str(output.output.trim_end());
                text.push_str(&format!("\n— {}", shell_state(&output.command)));
                text
            })
        }
    }
}

/// Whether this command may name a project on another machine (L117): a
/// person's, or the general chat's own; never a lane agent's or a repo
/// chat's. ponsd on General's machine sends it.
fn may_name_elsewhere() -> bool {
    use pons_api::machines::elsewhere;
    elsewhere::general_run() || !pons_api::chat::approvals::in_run()
}

fn refuse_elsewhere<'a>(repos: impl IntoIterator<Item = &'a str>) -> Result<()> {
    use pons_api::machines::elsewhere;
    if repos.into_iter().any(elsewhere::is_reference) && !may_name_elsewhere() {
        bail!(elsewhere::NOT_FOR_RUNS);
    }
    Ok(())
}

async fn general_command(out: &Output, command: GeneralCommand) -> Result<()> {
    use pons_api::chat::general::{GeneralSent, Overview, Watch};
    let dir = match command {
        GeneralCommand::Status | GeneralCommand::Watches => {
            PathBuf::from(pons_api::chat::general::GENERAL_ID)
        }
        _ => pons_api::chat::general::ensure().map_err(|e| anyhow!(e))?,
    };
    let watch_lines = |watches: &[Watch]| {
        if watches.is_empty() {
            return "No watches: the general chat gets nothing from the projects.".to_owned();
        }
        watches
            .iter()
            .map(|w| {
                format!(
                    "{}  {}
    {}",
                    w.id,
                    w.repos
                        .iter()
                        .map(|r| r.label())
                        .collect::<Vec<_>>()
                        .join(", "),
                    w.instructions
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    match command {
        GeneralCommand::Status => {
            let mut o: Overview = call(&dir, Request::GeneralStatus).await?;
            // The owner's other machines (L117), for a person or the general chat.
            if may_name_elsewhere() && pons_api::machines::elsewhere::any_other() {
                match call::<Vec<pons_api::machines::elsewhere::MachineOverview>>(
                    &dir,
                    Request::GeneralMachines,
                )
                .await
                {
                    Ok(machines) => o.machines = machines,
                    Err(why) => o.machines_error = Some(why.to_string()),
                }
            }
            out.print(&o, || {
                let mut text = String::new();
                for r in &o.repos {
                    let mut parts = Vec::new();
                    if let Some(c) = &r.chat {
                        parts.push(if c.running {
                            "chat working".to_owned()
                        } else {
                            "chat idle".to_owned()
                        });
                        if c.queued > 0 {
                            parts.push(format!("{} queued", c.queued));
                        }
                        if !c.approvals.is_empty() {
                            parts.push(format!("{} waiting for you", c.approvals.len()));
                        }
                    } else {
                        parts.push("chat not used".to_owned());
                    }
                    if !r.running_agents.is_empty() {
                        parts.push(format!("{} agent(s) running", r.running_agents.len()));
                    }
                    if r.watched {
                        parts.push("watched".to_owned());
                    }
                    if let Some(id) = r.awaiting_reply {
                        parts.push(format!("hasn't answered message {id}"));
                    }
                    text.push_str(&format!("{}  {}\n", r.name, parts.join(", ")));
                }
                for m in &o.machines {
                    text.push_str(&format!("\nOn {}:", m.name));
                    if let Some(why) = &m.error {
                        text.push_str(&format!(" {why}"));
                    }
                    text.push('\n');
                    for r in &m.repos {
                        text.push_str(&format!(
                            "  {}  {}\n",
                            r["name"].as_str().unwrap_or("?"),
                            r["path"].as_str().unwrap_or("?")
                        ));
                    }
                }
                if let Some(why) = &o.machines_error {
                    text.push_str(&format!("\nYour other computers: {why}\n"));
                }
                text.push_str(&format!("\n{}", watch_lines(&o.watches)));
                text
            })
        }
        GeneralCommand::Watches => {
            let w: Vec<Watch> = call(&dir, Request::GeneralWatches).await?;
            out.print(&w, || watch_lines(&w))
        }
        GeneralCommand::Watch {
            repos,
            instructions,
        } => {
            refuse_elsewhere(repos.iter().map(String::as_str))?;
            let w: Watch = call(
                &dir,
                Request::GeneralWatch {
                    repos,
                    instructions,
                    by: std::env::var("PONS_ACTOR").ok(),
                },
            )
            .await?;
            out.print(&w, || {
                format!(
                    "Watching {} (watch {}). Stop with `pons general unwatch --id {}`.",
                    w.repos
                        .iter()
                        .map(|r| r.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    w.id,
                    w.id
                )
            })
        }
        GeneralCommand::Unwatch { repos, id, all } => {
            let left: Vec<Watch> = call(&dir, Request::GeneralUnwatch { id, repos, all }).await?;
            out.print(&left, || watch_lines(&left))
        }
        GeneralCommand::Send {
            repo,
            message,
            actor,
        } => {
            refuse_elsewhere([repo.as_str()])?;
            let from = chat_message_actor(actor)?;
            let sent: GeneralSent = call(
                &dir,
                Request::GeneralSend {
                    repo,
                    text: message,
                    from: Some(from),
                },
            )
            .await?;
            out.print(&sent, || {
                format!(
                    "Sent to {}'s main chat (message {}); its answer goes to the general chat.",
                    sent.repo.label(),
                    sent.sent.id
                )
            })
        }
    }
}

/// "running", "exit 0", "stopped".
fn shell_state(cmd: &pons_api::chat::shell::ShellCommand) -> String {
    if cmd.running {
        format!(
            "command {} is running (pons chat run-stop {})",
            cmd.id, cmd.id
        )
    } else if cmd.stopped {
        format!("command {} was stopped", cmd.id)
    } else {
        match cmd.exit_code {
            Some(code) => format!("command {} exited with {code}", cmd.id),
            None => format!("command {} ended", cmd.id),
        }
    }
}

/// Only a person answers approvals and questions. The chats (the general
/// chat included), agents and every command they start carry their run in
/// the environment, whatever actor they claim and whichever repo they name.
fn refuse_answer_in_runs() -> Result<()> {
    if pons_api::chat::approvals::in_run() {
        bail!("only a person can answer an approval, not a chat or an agent");
    }
    Ok(())
}

/// `pons chat decision ...` (L116).
async fn decision(command: DecisionCommand, cwd: &Path, out: &Output) -> Result<()> {
    use decisions::{DecisionAnswer, DecisionOption, DecisionSent, NewDecision};
    let person = matches!(
        command,
        DecisionCommand::Answer { .. } | DecisionCommand::Dismiss { .. }
    );
    if person && pons_api::chat::approvals::in_run() {
        bail!("only a person can answer or dismiss a decision, not the chat or an agent");
    }
    if !person && std::env::var_os("PONS_LANE").is_some() {
        bail!("decisions are the chat's; say what needs deciding in your answer");
    }
    let by = std::env::var("PONS_ACTOR")
        .ok()
        .filter(|a| !a.trim().is_empty());
    // A person in their own terminal (runs were refused above), named:
    // ponsd doesn't assume who answers (L138).
    let person = || {
        by.clone()
            .or_else(|| Some(pons_core::Actor::human(pons_platform::user_name()).to_string()))
    };
    let cli = || Some(pons_api::via::Via::said(pons_api::via::ClientKind::Cli));
    match command {
        DecisionCommand::Answer {
            id,
            option,
            message,
            clarify,
            request_id,
            expected_rev,
        } => {
            let asking = clarify.is_some();
            let sent: DecisionSent = call(
                cwd,
                Request::ChatDecisionAnswer {
                    answer: DecisionAnswer {
                        id,
                        option,
                        text: message,
                        clarify,
                        request_id,
                        expected_rev,
                        by: person(),
                        via: cli(),
                    },
                },
            )
            .await?;
            out.print(&sent, || {
                if asking {
                    return format!("Decision {id} is still open. See the question and explanation starting at entry {}.", sent.sent.id);
                }
                format!(
                    "Answered decision {id}: {} (sent as message {})",
                    sent.decision.answer.as_deref().unwrap_or_default(),
                    sent.sent.id
                )
            })
        }
        DecisionCommand::Dismiss { id } => {
            let d: Decision = call(
                cwd,
                Request::ChatDecisionDismiss {
                    id,
                    by: person(),
                    via: cli(),
                },
            )
            .await?;
            out.print(&d, || format!("Dismissed decision {id}."))
        }
        DecisionCommand::Add {
            question,
            options,
            recommend,
            reason,
            context,
        } => {
            let options = options
                .iter()
                .map(|o| match o.split_once('=') {
                    Some((label, description)) => DecisionOption {
                        label: label.to_owned(),
                        description: Some(description.to_owned()),
                    },
                    None => DecisionOption {
                        label: o.clone(),
                        description: None,
                    },
                })
                .collect();
            let added: Vec<Decision> = call(
                cwd,
                Request::ChatDecisionAdd {
                    decisions: vec![NewDecision {
                        question,
                        context,
                        options,
                        recommended: recommend,
                        reason,
                    }],
                    by,
                },
            )
            .await?;
            out.print(&added, || {
                added
                    .iter()
                    .map(decisions::render)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        }
        DecisionCommand::Withdraw { ids, reason } => {
            let done: Vec<Decision> = call(
                cwd,
                Request::ChatDecisionWithdraw {
                    ids,
                    reason,
                    by,
                    via: cli(),
                },
            )
            .await?;
            out.print(&done, || match done.len() {
                1 => "Withdrew 1 decision.".to_owned(),
                n => format!("Withdrew {n} decisions."),
            })
        }
        DecisionCommand::Mark {
            id,
            answer,
            message,
        } => {
            let d: Decision = call(
                cwd,
                Request::ChatDecisionMark {
                    id,
                    answer,
                    message,
                    by,
                    via: cli(),
                    in_general: false,
                },
            )
            .await?;
            out.print(&d, || decisions::render(&d))
        }
    }
}

/// `pons chat run`: start the command, then follow its output until it ends.
async fn chat_run(
    cwd: &Path,
    out: &Output,
    command: String,
    lane: Option<String>,
    detach: bool,
) -> Result<()> {
    // An agent's shell ($PONS_ACTOR) is refused: `!` commands are a person's.
    let by = std::env::var("PONS_ACTOR")
        .ok()
        .filter(|a| !a.trim().is_empty())
        .map(Ok)
        .unwrap_or_else(|| actor_or_user(None))?;
    let cmd: pons_api::chat::shell::ShellCommand = call(
        cwd,
        Request::ChatRun {
            command,
            lane: lane.clone(),
            by: Some(by),
        },
    )
    .await?;
    if detach {
        return out.print(&cmd, || {
            format!(
                "Running command {id} in {}.\n  output: pons chat run-output {id}\n  stop:   pons chat run-stop {id}",
                cmd.cwd,
                id = cmd.id
            )
        });
    }
    if !out.json {
        eprintln!(
            "$ {}   (command {id} in {}; Ctrl-C leaves it running, pons chat run-stop {id} stops it)",
            cmd.command,
            cmd.cwd,
            id = cmd.id
        );
    }
    let mut offset = 0;
    let last = loop {
        let part: pons_api::chat::shell::ShellOutput = call(
            cwd,
            Request::ChatRunOutput {
                id: cmd.id,
                lane: lane.clone(),
                offset: Some(offset),
            },
        )
        .await?;
        if !out.json && !part.output.is_empty() {
            use std::io::Write as _;
            print!("{}", part.output);
            let _ = std::io::stdout().flush();
        }
        let more = part.next_offset > offset;
        offset = part.next_offset;
        if !part.command.running && !more {
            break part.command;
        }
        if !more {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
    };
    if out.json {
        let full: pons_api::chat::shell::ShellOutput = call(
            cwd,
            Request::ChatRunOutput {
                id: cmd.id,
                lane,
                offset: None,
            },
        )
        .await?;
        println!("{}", serde_json::to_string_pretty(&full)?);
    } else {
        eprintln!("— {}", shell_state(&last));
    }
    match (last.stopped, last.exit_code) {
        (false, Some(0)) => Ok(()),
        _ => bail!("{}", shell_state(&last)),
    }
}

/// `pons chat status` lines for the chat's running commands: background
/// tasks, each with its id for `pons chat task stop`, and the turn's
/// foreground ones.
fn background_lines(status: &pons_api::ChatStatus) -> String {
    let mut out = String::new();
    let now = status.host_now.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    });
    let line = |t: &pons_api::chat::live::BackgroundTask| {
        let what = pons_api::chat::tasks::short_label(t, 100);
        let secs = ((now - t.started_at) / 1000).max(0);
        let state = if t.stopping { "stopping" } else { "running" };
        format!("\n    {} {what} ({state}, {})", t.id, short_duration(secs))
    };
    if !status.background_tasks.is_empty() {
        out.push_str(&format!(
            "\n  background ({}; stop one with `pons chat task stop <id>`, all with `pons chat stop --background`):",
            status.background_tasks.len()
        ));
        for t in &status.background_tasks {
            out.push_str(&line(t));
        }
    }
    if !status.foreground_tasks.is_empty() {
        out.push_str("\n  running now (in the turn; stop the turn with `pons chat stop`):");
        for t in &status.foreground_tasks {
            out.push_str(&line(t));
        }
    }
    out
}

/// "45s", "3m 05s", "1h 02m".
fn short_duration(secs: i64) -> String {
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}

/// "42k of 200k tokens (21%)".
fn context_line(status: &pons_api::ChatStatus) -> String {
    if status.context_tokens == 0 {
        // A first turn still in flight hasn't reported usage yet; a started,
        // idle session with none (a recovered interruption) is unknown.
        return if status.agent_started && !status.running {
            "(context usage unavailable)"
        } else {
            "(no turns yet this session)"
        }
        .to_owned();
    }
    if status.context_limit == 0 {
        return format!(
            "{} tokens (context window unavailable)",
            pons_core::runs::human_count(status.context_tokens)
        );
    }
    format!(
        "{} of {} tokens ({}%)",
        pons_core::runs::human_count(status.context_tokens),
        pons_core::runs::human_count(status.context_limit),
        status.context_tokens * 100 / status.context_limit.max(1)
    )
}

fn render_chat(entries: &[pons_api::ChatEntry]) -> String {
    entries
        .iter()
        .map(pons_api::render_entry)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_cli_status(s: &pons_api::cli_tools::CliStatus) -> String {
    use pons_api::cli_tools::Advice;
    let mut lines = Vec::new();
    match &s.bundled {
        Some(b) => lines.push(format!(
            "bundled: pons {} in {}",
            b.version.as_deref().unwrap_or("?"),
            b.dir.display()
        )),
        None => lines.push("bundled: none (this pons isn't from Pons.app)".to_owned()),
    }
    match &s.installed {
        Some(i) => lines.push(format!(
            "on PATH: {} -> {} ({}, {:?})",
            i.path.display(),
            i.target.display(),
            i.version.as_deref().unwrap_or("version unknown"),
            i.owner
        )),
        None => lines.push("on PATH: no pons on your login shell's PATH".to_owned()),
    }
    if let Some(link) = &s.link
        && matches!(s.advice, Advice::Install | Advice::Update | Advice::Relink)
    {
        lines.push(format!("install would link {}", link.path.display()));
        if let Some(hint) = &link.path_hint {
            lines.push(hint.clone());
        }
    }
    if let Some(p) = &s.profile_line {
        lines.push(format!("PATH line: {}", p.display()));
    }
    if let Some(shadow) = &s.shadow {
        lines.push(format!(
            "{} comes first on your PATH, ahead of {}",
            shadow.path.display(),
            shadow.ours.display()
        ));
    }
    lines.join("\n")
}

fn print_chat(out: &Output, entries: &[pons_api::ChatEntry]) {
    if out.json {
        return;
    }
    let text = render_chat(entries);
    if !text.is_empty() {
        println!("{text}");
    }
}

/// Print chat entries after `since` as they arrive. With `until` (a message
/// id), stop when the turn answering it ends; returns the entries seen and
/// the turn's error, if it failed.
async fn follow_chat(
    cwd: &Path,
    out: &Output,
    mut since: u64,
    until: Option<u64>,
) -> Result<(Vec<pons_api::ChatEntry>, Option<String>)> {
    use pons_api::ChatEntryKind;
    let mut seen = Vec::new();
    let mut turn = None;
    loop {
        let log: pons_api::ChatLog = call(
            cwd,
            Request::ChatLog {
                since: Some(since),
                limit: None,
                wait_ms: Some(pons_api::CHAT_MAX_WAIT_MS),
                decisions_rev: None,
            },
        )
        .await?;
        print_chat(out, &log.entries);
        for entry in log.entries {
            since = since.max(entry.seq);
            match &entry.entry {
                ChatEntryKind::TurnStart { messages, .. }
                | ChatEntryKind::TurnInput { messages }
                    if until.is_some_and(|id| messages.contains(&id)) =>
                {
                    turn = entry.turn;
                }
                ChatEntryKind::TurnEnd { stopped, error, .. }
                    if turn.is_some() && entry.turn == turn =>
                {
                    let failed = match (stopped, error) {
                        (true, _) => Some("stopped".to_owned()),
                        (false, e) => e.clone(),
                    };
                    seen.push(entry);
                    return Ok((seen, failed));
                }
                _ => {}
            }
            seen.push(entry);
        }
    }
}

/// `[tester · tier fast] ` for a run's step, or nothing.
fn step_tag(role: Option<&str>, tier: Option<&str>) -> String {
    match (role, tier) {
        (None, None) => String::new(),
        (Some(r), None) => format!("[{r}] "),
        (None, Some(t)) => format!("[tier {t}] "),
        (Some(r), Some(t)) => format!("[{r} · tier {t}] "),
    }
}

fn render_agent_queue(q: &pons_api::AgentQueue) -> String {
    let mut lines = Vec::new();
    if let Some(run) = &q.current {
        let state = match (run.running, run.exit_code) {
            (true, _) => "running".to_owned(),
            (false, Some(0)) => "done".to_owned(),
            (false, Some(c)) => format!("exit {c}"),
            (false, None) => "stopped".to_owned(),
        };
        lines.push(format!(
            "now:  {}{} {} ({state})",
            step_tag(run.role.as_deref(), run.tier.as_deref()),
            run.agent,
            first_line(&run.task)
        ));
    }
    if let Some(p) = &q.paused {
        lines.push(format!("paused: {}", p.reason));
    }
    if q.items.is_empty() {
        lines.push(format!("No agents queued in lane {}.", q.lane));
    }
    for (i, item) in q.items.iter().enumerate() {
        lines.push(format!(
            "{:>2}. {:<4} {}{} {}",
            i + 1,
            item.id,
            step_tag(item.role.as_deref(), item.tier.as_deref()),
            item.agent,
            first_line(&item.task)
        ));
    }
    lines.join("\n")
}

/// Like [`follow_chat`], for a lane agent's chat.
async fn follow_agent_chat(
    cwd: &Path,
    out: &Output,
    lane: &str,
    mut since: u64,
    until: Option<u64>,
) -> Result<(Vec<pons_api::ChatEntry>, Option<String>)> {
    use pons_api::ChatEntryKind;
    let mut seen = Vec::new();
    let mut turn = None;
    loop {
        let wait = std::time::Duration::from_millis(pons_api::AGENT_CHAT_MAX_WAIT_MS);
        let log = pons_api::agent_chat_log(cwd, lane, Some(since), None, Some(wait))
            .await
            .map_err(|e| anyhow!(e))?;
        print_chat(out, &log.entries);
        for entry in log.entries {
            since = since.max(entry.seq);
            match &entry.entry {
                ChatEntryKind::TurnStart { messages, .. }
                    if until.is_some_and(|id| messages.contains(&id)) =>
                {
                    turn = entry.turn;
                }
                ChatEntryKind::TurnEnd { stopped, error, .. }
                    if turn.is_some() && entry.turn == turn =>
                {
                    let failed = match (stopped, error) {
                        (true, _) => Some("stopped".to_owned()),
                        (false, e) => e.clone(),
                    };
                    seen.push(entry);
                    return Ok((seen, failed));
                }
                _ => {}
            }
            seen.push(entry);
        }
        // The message was dropped (the chat was archived, or the turn
        // couldn't start): stop waiting for its turn.
        if let Some(id) = until
            && turn.is_none()
            && !log.status.running
            && !log.status.queue.iter().any(|m| m.id == id)
        {
            bail!("the message didn't run (see `pons agent chat-log {lane}`)");
        }
    }
}

fn render_exit(e: &pons_api::exit::ExitState) -> String {
    use pons_api::exit::{ExitOutcome, ExitPhase};
    let mut text = match (e.phase, e.outcome) {
        (ExitPhase::Queued, _) => "exit queued".to_owned(),
        (ExitPhase::Waiting, _) => "exit queued: waiting for running work".to_owned(),
        (ExitPhase::Finishing, _) => "exit: finishing".to_owned(),
        (ExitPhase::Pausing, _) => "exit: pausing".to_owned(),
        (ExitPhase::Done, Some(ExitOutcome::Pause)) => "exit: paused".to_owned(),
        (ExitPhase::Done, _) => "exit: finished".to_owned(),
        (ExitPhase::Failed, _) => "exit: failed".to_owned(),
        (ExitPhase::Cancelled, _) => "exit: cancelled".to_owned(),
    };
    text.push_str(&format!(" (queued by {})", e.queued_by));
    for w in &e.waiting_for {
        text.push_str(&format!("\n  waiting for {w}"));
    }
    for r in &e.reasons {
        text.push_str(&format!("\n  can't finish: {r}"));
    }
    for l in &e.lanes {
        text.push_str(&format!(
            "\n  {} {:?}{}",
            l.lane,
            l.state,
            l.detail
                .as_deref()
                .map(|d| format!(": {d}"))
                .unwrap_or_default()
        ));
    }
    if let Some(s) = &e.summary {
        text.push_str(&format!("\n{s}"));
    }
    if let Some(err) = &e.error {
        text.push_str(&format!("\nerror: {err}"));
    }
    text
}

fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn render_lane_cost(report: &pons_api::lane_cost::LaneCostReport) -> String {
    use pons_api::lane_clean::human_bytes;
    use pons_engine::{BlocksShared, CostTally};
    let count = |n: u64| {
        let digits = n.to_string();
        let mut out = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(c);
        }
        out
    };
    let sizes = |t: &CostTally, shared: Option<BlocksShared>| {
        let n = |k: u64, one: &str, many: &str| {
            format!("{} {}", count(k), if k == 1 { one } else { many })
        };
        let mut parts = vec![
            n(t.files, "file", "files"),
            n(t.folders, "folder", "folders"),
        ];
        if t.links > 0 {
            parts.push(n(t.links, "link", "links"));
        }
        parts.push(format!("{} of data", human_bytes(t.bytes)));
        match t.allocated_bytes {
            Some(a) => parts.push(format!("{} allocated", human_bytes(a))),
            // A sum where some lane's couldn't be read (Windows lanes
            // aren't asked; not worth a word when none is).
            None if shared.is_none()
                && report
                    .lanes
                    .iter()
                    .any(|l| l.total.allocated_bytes.is_some()) =>
            {
                parts.push("allocated not known for every lane".into())
            }
            None => {}
        }
        match (t.private_bytes, shared) {
            (Some(p), _) => parts.push(format!("{} its own", human_bytes(p))),
            (None, Some(BlocksShared::Unknown)) => parts.push("shared blocks unknown".into()),
            (None, None) if report.lanes.iter().any(|l| l.total.private_bytes.is_some()) => {
                parts.push("its own not known for every lane".into())
            }
            _ => {}
        }
        parts.join(", ")
    };
    let mut lines = Vec::new();
    if report.lanes.is_empty() && report.errors.is_empty() {
        return "No lanes.".into();
    }
    for lane in &report.lanes {
        let fs = lane.filesystem.as_deref().unwrap_or("file system unknown");
        lines.push(format!("{} ({fs}): {}", lane.lane, lane.path));
        lines.push(format!(
            "  all: {}",
            sizes(&lane.total, Some(lane.blocks_shared))
        ));
        match &lane.build_output_unknown {
            Some(why) => lines.push(format!("  build output: can't tell ({why})")),
            None if lane.build_output.entries() == 0 => {
                lines.push("  build output: none".into());
            }
            None => lines.push(format!(
                "  build output ({}): {}",
                lane.build_output_paths.join(", "),
                sizes(&lane.build_output, Some(lane.blocks_shared))
            )),
        }
        let mut books = Vec::new();
        if let Some(b) = lane.tree_state_bytes {
            books.push(format!("jj stat cache {}", human_bytes(b)));
        }
        if let Some(b) = lane.git_index_bytes {
            books.push(format!("git index {}", human_bytes(b)));
        }
        if !books.is_empty() {
            lines.push(format!("  {}", books.join(", ")));
        }
        if lane.unreadable > 0 {
            lines.push(format!("  {} entries couldn't be read", lane.unreadable));
        }
        if lane.other_filesystems > 0 {
            lines.push(format!(
                "  {} folders on another file system left out",
                lane.other_filesystems
            ));
        }
    }
    if report.lanes.len() > 1 {
        let incomplete = if report.incomplete {
            " (incomplete: some lanes or entries couldn't be measured, see above and below)"
        } else {
            ""
        };
        lines.push(format!(
            "All lanes{incomplete}: {}",
            sizes(&report.total, None)
        ));
        lines.push(format!(
            "  build output: {}; jj stat caches {}, git indexes {}",
            sizes(&report.build_output, None),
            human_bytes(report.tree_state_bytes),
            human_bytes(report.git_index_bytes)
        ));
    }
    let shared: Vec<BlocksShared> = report.lanes.iter().map(|l| l.blocks_shared).collect();
    if shared.contains(&BlocksShared::Measured) {
        lines.push(
            "\"Its own\" is blocks no other file shares (APFS): about what removing the lane \
frees, besides file system records for its files and folders."
                .into(),
        );
    }
    if shared.contains(&BlocksShared::Unknown) {
        lines.push(
            "Clones may share blocks here and the file system doesn't say how many: allocated is \
an upper bound. Compare free space before and after making a lane for the real figure."
                .into(),
        );
    }
    for e in &report.errors {
        lines.push(format!("couldn't measure {e}"));
    }
    lines.join("\n")
}

fn render_lane_clean(report: &pons_api::LaneCleanReport) -> String {
    use pons_api::lane_clean::human_bytes;
    if report.lanes.is_empty() {
        return "No finished lanes.".into();
    }
    let mut lines = Vec::new();
    for lane in &report.lanes {
        match lane.status.as_str() {
            "skipped" => lines.push(format!(
                "{}: left alone, {}",
                lane.lane,
                lane.reason.as_deref().unwrap_or("busy")
            )),
            "nothing" => lines.push(format!("{}: no build output", lane.lane)),
            status => {
                let verb = if status == "would_clean" {
                    "would delete"
                } else {
                    "deleted"
                };
                lines.push(format!("{}: {verb} {}", lane.lane, human_bytes(lane.bytes)));
                for item in &lane.items {
                    lines.push(format!("  {}  {}", item.path, human_bytes(item.bytes)));
                }
            }
        }
        for left in &lane.left {
            lines.push(format!("  kept {}: {}", left.path, left.reason));
        }
    }
    if report.lanes.len() > 1 && report.bytes > 0 {
        lines.push(format!(
            "{} {} in all",
            if report.dry_run {
                "Would free up to"
            } else {
                "Freed up to"
            },
            human_bytes(report.bytes)
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn codex_chat_selection_and_unknown_cost() {
        let parsed = Cli::try_parse_from([
            "pons",
            "chat",
            "send",
            "hello",
            "--subscription",
            "codex",
            "--model",
            "gpt-6-sol",
            "--effort",
            "xhigh",
        ]);
        assert!(parsed.is_ok());
        assert_eq!(chat_cost(0.0, 1), "unknown");
        assert_eq!(chat_cost(1.25, 2), "est. $1.25 + unknown");
        let request: Request = serde_json::from_value(serde_json::json!({"method":"chat_send", "params":{"text":"hello", "subscription":"codex"}})).unwrap();
        assert_eq!(request.action(), pons_core::permissions::Action::Settings);
        let request: Request = serde_json::from_value(
            serde_json::json!({"method":"chat_send", "params":{"text":"hello"}}),
        )
        .unwrap();
        assert_eq!(request.action(), pons_core::permissions::Action::AgentStart);
    }

    #[test]
    fn chat_context_distinguishes_unknown_usage_from_an_empty_session() {
        let mut status: pons_api::ChatStatus = serde_json::from_value(serde_json::json!({
            "backend":"codex", "repo":"/test", "running":false, "turn":null,
            "turn_started_at":null, "queued":0, "queue":[], "session_id":null,
            "model":null, "turns":0, "cost_usd":0.0, "total_tokens":0, "last_seq":0
        }))
        .unwrap();
        assert_eq!(context_line(&status), "(no turns yet this session)");
        status.agent_started = true;
        status.running = true; // a first turn in flight, as before
        assert_eq!(context_line(&status), "(no turns yet this session)");
        status.running = false;
        status.turns = 3;
        status.session_id = Some("recovered-thread".into());
        assert_eq!(context_line(&status), "(context usage unavailable)");
        status.context_tokens = 70;
        assert_eq!(
            context_line(&status),
            "70 tokens (context window unavailable)"
        );
        status.context_limit = 2000;
        assert_eq!(context_line(&status), "70 of 2k tokens (3%)");
    }

    /// A tool nobody classified would have no rule for chats and agents.
    #[test]
    fn every_mcp_tool_says_who_may_use_it() {
        use pons_api::chat::approvals::*;
        let lists = [
            PONS_READ_TOOLS,
            PONS_LANE_TOOLS,
            GENERAL_TOOLS,
            CHAT_ONLY_TOOLS,
            CHAT_SELF_TOOLS,
            DECISION_TOOLS,
            CHAT_SESSION_TOOLS,
            OWNER_ONLY,
            ASK_OWNER,
            PROMPT_TOOLS,
            MODE_TOOLS,
        ];
        let tools = crate::mcp::tool_names();
        for tool in &tools {
            let n = lists.iter().filter(|l| l.contains(&tool.as_str())).count();
            assert_eq!(
                n, 1,
                "{tool} is in {n} of the tool lists in pons-api's chat/approvals.rs; put it in one"
            );
        }
        for tool in lists.concat() {
            assert!(tools.iter().any(|t| t == tool), "{tool} isn't an MCP tool");
        }
    }

    #[test]
    fn every_tool_matches_the_claude_policy_table() {
        use pons_api::chat::tool_policy::{Rule, rule};
        let table = include_str!("../../../crates/pons-api/tests/fixtures/chat_tool_policy.tsv");
        let mut names = Vec::new();
        for line in table.lines().filter(|l| !l.starts_with('#')) {
            let columns: Vec<_> = line.split('\t').collect();
            names.push(columns[0].to_owned());
            for (general, expected) in [(false, columns[1]), (true, columns[2])] {
                let expected = match expected {
                    "allow" => Rule::Allow,
                    "deny" => Rule::Deny,
                    "ask" => Rule::Ask,
                    "prompt" => Rule::Prompt,
                    _ => panic!("bad table"),
                };
                assert_eq!(
                    rule(columns[0], general),
                    expected,
                    "{} general={general}",
                    columns[0]
                );
            }
        }
        let mut tools = mcp::tool_names();
        tools.sort();
        assert_eq!(
            names, tools,
            "update the reviewed policy table for new tools"
        );
    }

    /// Baseline rule: everything a user can do is also an MCP tool. Every
    /// CLI command must map to a tool here, or the build's tests fail.
    #[test]
    fn every_command_has_an_mcp_tool() {
        let mapping: &[(&str, &str)] = &[
            ("init", "pons_init"),
            ("clone", "pons_clone"),
            ("create", "pons_create"),
            ("lane new", "pons_lane_new"),
            ("lane list", "pons_lanes"),
            ("lane show", "pons_status"),
            ("lane describe", "pons_lane_describe"),
            ("lane rm", "pons_lane_rm"),
            ("lane clean", "pons_lane_clean"),
            ("lane cost", "pons_lane_cost"),
            ("lane scope", "pons_lane_scope"),
            ("approve", "pons_approve"),
            ("lanes", "pons_lanes"),
            ("status", "pons_status"),
            ("snapshot", "pons_snapshot"),
            ("sync", "pons_sync"),
            ("land", "pons_land"),
            ("why", "pons_why"),
            ("review", "pons_review"),
            ("overlaps", "pons_overlaps"),
            ("conflicts", "pons_conflicts"),
            ("test", "pons_test"),
            ("log", "pons_log"),
            ("files", "pons_files"),
            ("cost", "pons_cost"),
            ("ask", "pons_ask"),
            ("repos list", "pons_repos"),
            ("repos add", "pons_repo_add"),
            ("repos rm", "pons_repo_remove"),
            ("assets list", "pons_assets"),
            ("assets inherit", "pons_assets_inherit"),
            ("assets apply", "pons_assets_apply"),
            ("assets drift", "pons_assets_drift"),
            ("library list", "pons_library_list"),
            ("library add", "pons_library_add"),
            ("library show", "pons_library_show"),
            ("library rm", "pons_library_remove"),
            ("library profile new", "pons_library_profile_new"),
            ("library profile edit", "pons_library_profile_edit"),
            ("library profile list", "pons_library_profile_list"),
            ("adopt", "pons_adopt"),
            ("fetch", "pons_fetch"),
            ("push", "pons_push"),
            ("add-remote", "pons_add_remote"),
            ("unland", "pons_unland"),
            ("authority", "pons_authority"),
            ("publish", "pons_publish"),
            ("lane-clone", "pons_lane_clone"),
            ("lane-cleanup", "pons_lane_cleanup"),
            ("build-cache", "pons_build_cache"),
            ("deploy", "pons_deploy"),
            ("exit queue", "pons_exit_queue"),
            ("exit cancel", "pons_exit_cancel"),
            ("exit status", "pons_exit_status"),
            ("agent start", "pons_agent_start"),
            ("agent list", "pons_agents"),
            ("agent log", "pons_agent_log"),
            ("agent stop", "pons_agent_stop"),
            ("agent send", "pons_agent_send"),
            ("agent chat-log", "pons_agent_chat_log"),
            ("agent config show", "pons_agent_options"),
            ("agent config set", "pons_agent_config_set"),
            ("agent config unset", "pons_agent_config_unset"),
            ("agent queue", "pons_agent_queue"),
            ("agent unqueue", "pons_agent_unqueue"),
            // Internal: the background runner `pons agent send` starts.
            ("agent worker", ""),
            #[cfg(windows)]
            ("supervise", ""),
            // Internal: the wrapper around a sandboxed agent.
            ("door", ""),
            ("chat send", "pons_chat_send"),
            ("chat log", "pons_chat_log"),
            ("chat open", "pons_chat_open"),
            ("chat threads", "pons_chat_threads"),
            ("chat status", "pons_chat_status"),
            ("chat stop", "pons_chat_stop"),
            ("chat unsend", "pons_chat_unsend"),
            ("chat attachment", "pons_chat_attachment"),
            ("chat reset", "pons_chat_reset"),
            ("chat events", "pons_chat_events"),
            ("chat end", "pons_chat_end"),
            ("chat handoff-end", "pons_chat_handoff_end"),
            ("chat sessions", "pons_chat_sessions"),
            ("chat show", "pons_chat_show"),
            ("chat delete", "pons_chat_delete"),
            ("chat briefing", "pons_chat_briefing"),
            ("general status", "pons_general_status"),
            ("general watches", "pons_general_watches"),
            ("general watch", "pons_general_watch"),
            ("general unwatch", "pons_general_unwatch"),
            ("general send", "pons_general_send"),
            ("chat approvals", "pons_chat_approvals"),
            ("chat answer", "pons_chat_answer"),
            ("chat run", "pons_chat_run"),
            ("chat run-stop", "pons_chat_run_stop"),
            ("chat run-output", "pons_chat_run_output"),
            ("chat mode", "pons_chat_mode"),
            ("chat reply", "pons_chat_reply"),
            ("chat decisions", "pons_decisions"),
            ("chat decision add", "pons_decision_add"),
            ("chat decision withdraw", "pons_decision_withdraw"),
            ("chat decision mark", "pons_decision_mark"),
            ("chat decision answer", "pons_decision_answer"),
            ("chat decision dismiss", "pons_decision_dismiss"),
            ("chat task stop", "pons_chat_task_stop"),
            // Internal: the background runner `pons chat send` starts.
            ("chat worker", ""),
            // Internal: the chat's PreToolUse hook for Bash (#247).
            ("chat hook bash", ""),
            ("preview start", "pons_preview_start"),
            ("preview list", "pons_previews"),
            ("preview status", "pons_preview_status"),
            ("preview stop", "pons_preview_stop"),
            ("preview logs", "pons_preview_logs"),
            ("checkpoints", "pons_checkpoints"),
            ("undo", "pons_undo"),
            ("scan", "pons_scan"),
            ("note", "pons_note"),
            ("queue add", "pons_queue_add"),
            ("queue list", "pons_queue_list"),
            ("queue rm", "pons_queue_remove"),
            ("queue run", "pons_queue_run"),
            ("set new", "pons_set_new"),
            ("set attach", "pons_set_attach"),
            ("set detach", "pons_set_detach"),
            ("set list", "pons_set_list"),
            ("set status", "pons_set_status"),
            ("set land", "pons_set_land"),
            ("set rm", "pons_set_remove"),
            ("task new", "pons_task_new"),
            ("task split", "pons_task_split"),
            ("task status", "pons_task_status"),
            ("task tree", "pons_tasks"),
            ("task step", "pons_task_step"),
            ("task retry", "pons_task_retry"),
            ("task land", "pons_task_land"),
            ("task rm", "pons_task_remove"),
            ("issue new", "pons_issue_new"),
            ("issue list", "pons_issue_list"),
            ("issue show", "pons_issue_show"),
            ("issue edit", "pons_issue_edit"),
            ("issue comment", "pons_issue_comment"),
            ("issue close", "pons_issue_close"),
            ("issue reopen", "pons_issue_reopen"),
            ("issue sync", "pons_issue_sync"),
            ("secret set", "pons_secret_set"),
            ("secret list", "pons_secret_list"),
            ("secret rm", "pons_secret_remove"),
            ("secret grant", "pons_secret_grant"),
            ("secret revoke", "pons_secret_revoke"),
            ("secret rotate", "pons_secret_rotate"),
            ("secret import-env", "pons_secret_import_env"),
            ("secret run", "pons_secret_run"),
            ("secret ask", "pons_secret_ask"),
            ("secret requests", "pons_secret_requests"),
            ("secret fill", "pons_secret_fill"),
            ("secret decline", "pons_secret_decline"),
            ("secret delete", "pons_secret_delete"),
            ("mcp-connection list", "pons_mcp_connection_list"),
            ("mcp-connection add", "pons_mcp_connection_add"),
            ("mcp-connection rm", "pons_mcp_connection_remove"),
            ("mcp-connection grant", "pons_mcp_connection_grant"),
            ("mcp-connection revoke", "pons_mcp_connection_revoke"),
            ("mcp-connection sign-in", "pons_mcp_connection_sign_in"),
            ("mcp-connection status", "pons_mcp_connection_status"),
            ("connector list", "pons_connectors"),
            ("connector add", "pons_connector_add"),
            ("connector rm", "pons_connector_remove"),
            ("connector ask", "pons_connector_signin"),
            // Owner only, on the host: signing in and out opens the owner's
            // browser or deletes their sign-in (an agent asks with
            // pons_connector_signin, whose card the owner answers), and
            // dismissing a card is the owner's answer.
            ("connector sign-in", ""),
            ("connector cancel", ""),
            ("connector sign-out", ""),
            ("connector decline", ""),
            ("cli status", "pons_cli_status"),
            ("cli install", "pons_cli_install"),
            ("cli uninstall", "pons_cli_uninstall"),
            ("daemon install", "pons_daemon_install"),
            ("daemon uninstall", "pons_daemon_uninstall"),
            ("daemon restart", "pons_daemon_restart"),
            ("daemon status", "pons_daemon_status"),
            ("daemon serve-remote", "pons_daemon_serve_remote"),
            ("remote token create", "pons_remote_token_create"),
            ("remote token list", "pons_remote_token_list"),
            ("remote token revoke", "pons_remote_token_revoke"),
            ("remote token rename", "pons_remote_token_rename"),
            ("remote token scope", "pons_remote_token_scope"),
            ("remote token import", "pons_remote_token_import"),
            ("cloud connect", "pons_cloud_connect"),
            ("cloud status", "pons_cloud_status"),
            ("cloud disconnect", "pons_cloud_disconnect"),
            ("cloud repos", "pons_cloud_repos"),
            ("cloud host-clone", "pons_cloud_host_clone"),
            ("cloud clone", "pons_cloud_clone"),
            ("device code", "pons_device_code"),
            ("device join", "pons_device_join"),
            ("device add-ssh", "pons_device_add_ssh"),
            ("device list", "pons_devices"),
            ("machines list", "pons_machines"),
            // Owner only: an agent mustn't let a machine in.
            ("machines allow", ""),
            // Owner only too.
            ("machines general", ""),
            ("device rm", "pons_device_remove"),
            ("device rename", "pons_device_rename"),
            ("device label", "pons_device_label"),
            ("device route", "pons_device_route"),
            ("remote status", "pons_remote_status"),
            ("remote user list", "pons_remote_user_list"),
            ("remote user set", "pons_remote_user_set"),
            ("remote user rm", "pons_remote_user_remove"),
            ("remote can", "pons_remote_can"),
            ("remote push list", "pons_remote_push_list"),
            ("remote push rm", "pons_remote_push_remove"),
            ("trunk status", "pons_trunk_status"),
            ("trunk alerts", "pons_trunk_alerts"),
            ("trunk propose-revert", "pons_trunk_propose_revert"),
            ("trunk revert", "pons_trunk_revert"),
            ("account list", "pons_account_list"),
            ("account show", "pons_account_show"),
            ("account add", "pons_account_add"),
            ("account import-gh", "pons_account_import_gh"),
            ("account login", "pons_account_login_start"),
            ("account rm", "pons_account_remove"),
            ("account default", "pons_account_default"),
            ("account use", "pons_account_use"),
            ("github-app status", "pons_github_app_status"),
            ("github-app installations", "pons_github_app_installations"),
            ("github-app post-checks", "pons_github_app_post_checks"),
            // Owner only, on the host: agents can't create, install, remove
            // or change who's trusted (the browser flow and keychain are the
            // owner's), so these have no MCP tool.
            ("github-app create", ""),
            ("github-app install", ""),
            ("github-app remove", ""),
            ("github-app webhook", ""),
            ("github-app trust", ""),
            ("github-app untrust", ""),
            ("storage", "pons_storage"),
            ("disk-guard show", "pons_disk_guard"),
            ("disk-guard clean", "pons_disk_guard_clean"),
            ("disk-guard set", "pons_disk_guard_set"),
            ("disk-guard override", "pons_disk_guard_set"),
            ("notify list", "pons_notify_list"),
            ("notify set", "pons_notify_set"),
            ("notify test", "pons_notify_test"),
            // `pons mcp` is the MCP server itself.
            ("mcp", ""),
        ];
        fn leaves(cmd: &clap::Command, prefix: &str, out: &mut Vec<String>) {
            for sub in cmd.get_subcommands().filter(|s| s.get_name() != "help") {
                let name = format!("{prefix}{}", sub.get_name());
                if sub.has_subcommands() {
                    leaves(sub, &format!("{name} "), out);
                } else {
                    out.push(name);
                }
            }
        }
        let mut commands = Vec::new();
        leaves(&Cli::command(), "", &mut commands);
        let tools = mcp::tool_names();
        for command in &commands {
            let tool = mapping
                .iter()
                .find(|(c, _)| c == command)
                .unwrap_or_else(|| {
                    panic!(
                        "`pons {command}` has no MCP tool: add one in mcp.rs and to this mapping"
                    )
                })
                .1;
            assert!(
                tool.is_empty() || tools.iter().any(|t| t == tool),
                "MCP tool {tool} for `pons {command}` doesn't exist"
            );
        }
    }

    #[test]
    fn line_targets() {
        assert_eq!(split_line("src/a.rs:42"), ("src/a.rs", Some(42)));
        assert_eq!(split_line("src/a.rs"), ("src/a.rs", None));
        assert_eq!(split_line("weird:name"), ("weird:name", None));
    }
}
