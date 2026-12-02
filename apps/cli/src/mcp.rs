//! `pons mcp`: Pons as an MCP server on stdin/stdout.
//!
//! Register it with an agent once, from the repo (or any directory: every
//! tool takes an optional `repo` path):
//!
//! ```sh
//! claude mcp add pons -- pons mcp
//! codex mcp add pons -- pons mcp
//! ```
//!
//! Tool calls become `pons_api::Request`s and go through `dispatch`, so they
//! use `ponsd` when it's running (one writer per repo) and work without it.

use std::path::PathBuf;

use anyhow::Result;
use pons_api::{Request, dispatch};
use pons_core::Actor;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Clone)]
pub struct PonsMcp {
    default_repo: PathBuf,
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RepoArg {
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneArg {
    /// Lane name.
    pub lane: String,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct OptionalLaneArg {
    /// Lane name. Omit to act on the main checkout.
    pub lane: Option<String>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaneNewArgs {
    /// Short lane name: letters, digits, '-', '_' or '.'.
    pub name: String,
    /// What this change is for, in one line. Becomes the commit message.
    pub intent: String,
    /// Who is working: agent:<name>@<model>, e.g. agent:claude@claude-opus-5-5.
    /// Defaults to $PONS_ACTOR, else agent:unknown.
    pub actor: Option<String>,
    /// Link or id of the conversation driving this work. Defaults to $PONS_THREAD.
    pub thread: Option<String>,
    /// Path inside the repo. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DescribeArgs {
    /// Lane name.
    pub lane: String,
    /// The new intent for the lane's current change.
    pub intent: String,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LogArgs {
    /// How many landings to return (default 20).
    pub limit: Option<usize>,
    /// Path inside the repo or one of its lanes. Defaults to the directory the server started in.
    pub repo: Option<String>,
}

#[tool_router]
impl PonsMcp {
    pub fn new(default_repo: PathBuf) -> Self {
        Self {
            default_repo,
            tool_router: Self::tool_router(),
        }
    }

    fn repo(&self, repo: Option<String>) -> PathBuf {
        repo.map(PathBuf::from)
            .unwrap_or_else(|| self.default_repo.clone())
    }

    async fn run(
        &self,
        repo: Option<String>,
        request: Request,
    ) -> Result<CallToolResult, McpError> {
        match dispatch(&self.repo(repo), request).await {
            Ok(value) => Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
            )])),
            // Errors a model can act on (conflicts, bad names) are tool errors, not protocol errors.
            Err(message) => Ok(CallToolResult::error(vec![ContentBlock::text(message)])),
        }
    }

    #[tool(
        description = "List lanes with their changed files, conflicts and whether they're behind trunk."
    )]
    async fn pons_lanes(
        &self,
        Parameters(args): Parameters<RepoArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Lanes).await
    }

    #[tool(
        description = "Create a lane: an isolated working directory starting from trunk, for one change. \
Returns the lane's path; do all edits there."
    )]
    async fn pons_lane_new(
        &self,
        Parameters(args): Parameters<LaneNewArgs>,
    ) -> Result<CallToolResult, McpError> {
        let actor = args
            .actor
            .or_else(|| std::env::var("PONS_ACTOR").ok())
            .unwrap_or_else(|| "agent:unknown".to_owned());
        if let Err(e) = actor.parse::<Actor>() {
            return Err(McpError::invalid_params(e.0, None));
        }
        let thread = args.thread.or_else(|| std::env::var("PONS_THREAD").ok());
        self.run(
            args.repo,
            Request::LaneNew {
                name: args.name,
                intent: args.intent,
                actor,
                thread,
            },
        )
        .await
    }

    #[tool(
        description = "Show one lane: intent, actor, changed files, conflicts, and whether it's behind trunk."
    )]
    async fn pons_status(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Status { lane: args.lane })
            .await
    }

    #[tool(
        description = "Record what's on disk in a lane (or the main checkout) right now. \
Usually unnecessary: ponsd snapshots automatically, and status and land snapshot first."
    )]
    async fn pons_snapshot(
        &self,
        Parameters(args): Parameters<OptionalLaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Snapshot { lane: args.lane })
            .await
    }

    #[tool(
        description = "Move a lane (or the main checkout) onto the latest trunk, keeping its unlanded work. \
Conflicts are written into the files to resolve."
    )]
    async fn pons_sync(
        &self,
        Parameters(args): Parameters<OptionalLaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Sync { lane: args.lane }).await
    }

    #[tool(
        description = "Land a lane: rebase its change onto trunk, record provenance, and move trunk. \
If it conflicts, trunk is untouched and the conflicts are written into the lane to fix before landing again."
    )]
    async fn pons_land(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::Land { lane: args.lane }).await
    }

    #[tool(
        description = "Set the intent of a lane's current change, e.g. before starting the next change after landing."
    )]
    async fn pons_lane_describe(
        &self,
        Parameters(args): Parameters<DescribeArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::LaneDescribe {
                lane: args.lane,
                intent: args.intent,
            },
        )
        .await
    }

    #[tool(
        description = "Remove a lane and delete its working directory. Unlanded work in it is dropped."
    )]
    async fn pons_lane_rm(
        &self,
        Parameters(args): Parameters<LaneArg>,
    ) -> Result<CallToolResult, McpError> {
        self.run(args.repo, Request::LaneRemove { lane: args.lane })
            .await
    }

    #[tool(
        description = "Recent landings on trunk with who made them (actor, model), why (intent) and the conversation thread."
    )]
    async fn pons_log(
        &self,
        Parameters(args): Parameters<LogArgs>,
    ) -> Result<CallToolResult, McpError> {
        self.run(
            args.repo,
            Request::Log {
                limit: args.limit.unwrap_or(20),
            },
        )
        .await
    }
}

#[tool_handler(router = self.tool_router, instructions = "Pons is source control for agents. Work in a lane, not the main checkout: \
create one with pons_lane_new (give a clear intent), edit files in the lane directory it returns, \
check progress with pons_status, then pons_land to put the change on trunk. Edits are captured \
automatically; there is no add or commit step. If landing reports a conflict, fix the files marked \
with <<<<<<< ======= >>>>>>> in the lane and land again. Pass your identity as actor \
(agent:<name>@<model>) and your conversation link as thread so changes record who made them.")]
impl ServerHandler for PonsMcp {}

pub async fn serve(cwd: PathBuf) -> Result<()> {
    let service = PonsMcp::new(cwd).serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}
