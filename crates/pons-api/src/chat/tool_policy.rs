//! Backend-neutral chat policy. Claude renders the static rules; MCP enforces
//! the resolved decision, including the permission callback's input checks.
use std::path::{Path, PathBuf};

use pons_core::agent_settings::ApprovalMode;
use serde_json::Value;

use super::approvals::{self, Approval, ApprovalRequest, ApprovalStatus, Decision, Requester};

/// A static rule. `Prompt` leaves the decision to the permission callback
/// (or the backend's approval mode); `Ask` reaches it even in Full mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    Allow,
    Deny,
    Ask,
    Prompt,
}

/// The chat's Pons rules, shared with Claude's settings. Unknown tools reach
/// the policy instead of acquiring an implicit allow.
pub fn rule(tool: &str, general: bool) -> Rule {
    use approvals::*;
    if CHAT_SELF_TOOLS.contains(&tool) || OWNER_ONLY.contains(&tool) || PROMPT_TOOLS.contains(&tool)
    {
        Rule::Deny
    } else if GENERAL_TOOLS.contains(&tool) {
        if !general {
            Rule::Deny
        } else if ASK_IN_EVERY_MODE.contains(&tool) {
            Rule::Ask
        } else {
            Rule::Allow
        }
    } else if PONS_READ_TOOLS.contains(&tool)
        || (PONS_LANE_TOOLS.contains(&tool) && !matches!(tool, "pons_sync" | "pons_snapshot"))
        || DECISION_TOOLS.contains(&tool)
        || CHAT_SESSION_TOOLS.contains(&tool)
    {
        Rule::Allow
    } else {
        Rule::Prompt
    }
}

/// Static rules for Claude. Ordering follows the old settings for stable
/// session configuration. Input-dependent decisions remain in the callback.
pub fn rules(general: bool) -> impl Iterator<Item = (&'static str, Rule)> {
    use approvals::*;
    PONS_READ_TOOLS
        .iter()
        .chain(PONS_LANE_TOOLS)
        .chain(DECISION_TOOLS)
        .chain(CHAT_SESSION_TOOLS)
        .chain(CHAT_SELF_TOOLS)
        .chain(OWNER_ONLY)
        .chain(PROMPT_TOOLS)
        .chain(GENERAL_TOOLS)
        .map(move |&tool| (tool, rule(tool, general)))
}

/// The input-dependent Pons policy used by Claude's callback and enforcement.
/// Native file/command tools remain in `approvals::decide`.
pub(super) fn prompt_decision(
    root: &Path,
    requester: &Requester,
    pons: &str,
    input: &Value,
    always: &[String],
) -> Decision {
    use approvals::*;
    let name = format!("mcp__pons__{pons}");
    let tool = name.as_str();
    // An MCP connection's tool (L127): Pons can't tell what it does, so
    // a person says unless they always allowed it.
    if crate::mcp_connections::split_tool(pons).is_some() {
        return if always.iter().any(|a| a == tool) {
            Decision::Allow
        } else {
            Decision::Ask
        };
    }
    // A read tool used to change or reach what's the owner's (the build
    // cache's settings, checking a connection's server): refused, even
    // if a person once allowed the tool for good.
    if !OWNER_ONLY.contains(&pons)
        && let Some(why) = owner_only_refusal(pons, input)
    {
        return Decision::Deny(why);
    }
    let chat = matches!(requester, Requester::Chat { .. });
    // The general chat's tools (L112): its own, never a repo chat's or
    // an agent's. It messages a watched repo's chat without asking;
    // any other repo's chat only with the owner's yes.
    if GENERAL_TOOLS.contains(&pons) {
        if !(chat && super::general::is_general(root)) {
            return Decision::Deny(format!(
                "{pons} is the general chat's; repo chats and agents don't direct other chats"
            ));
        }
        let unwatched = pons == "pons_general_send"
            && !input
                .get("repo")
                .and_then(Value::as_str)
                .is_some_and(super::general::is_watched);
        if !unwatched {
            return Decision::Allow;
        }
    } else if OWNER_ONLY.contains(&pons)
        || PROMPT_TOOLS.contains(&pons)
        || (chat && rule(pons, super::general::is_general(root)) == Rule::Deny)
    {
        return Decision::Deny(format!(
            "{pons} isn't available to {}; a person does that",
            if chat { "the main chat" } else { "agents" }
        ));
    }
    if CHAT_SESSION_TOOLS.contains(&pons) {
        return if chat {
            Decision::Allow
        } else {
            Decision::Deny(format!(
                "{pons} is only available to the main chat, not lane agents"
            ))
        };
    }
    if DECISION_TOOLS.contains(&pons) {
        return if chat {
            Decision::Allow
        } else {
            Decision::Deny(format!(
                "{pons} is the chat's; say what needs deciding in your answer"
            ))
        };
    }
    // `pons mcp` asks the owner itself, once, in every mode.
    if ASK_OWNER.contains(&pons) && asks_owner(pons, input) {
        return Decision::Allow;
    }
    // Without a lane, sync and snapshot act on the main checkout.
    let lane_given = input.get("lane").is_some_and(|l| l.is_string());
    let lane_tool = PONS_LANE_TOOLS.contains(&pons)
        && (lane_given || !matches!(pons, "pons_sync" | "pons_snapshot"))
        && !another_lane(requester, pons, input);
    if PONS_READ_TOOLS.contains(&pons) || lane_tool {
        return Decision::Allow;
    }
    // The main chat's small-task loop is lane -> edit -> land, so landing
    // and messaging its agents don't ask (checks, protected paths and
    // secret scanning still gate a landing). Agents still ask to land.
    if chat && CHAT_ONLY_TOOLS.contains(&pons) {
        return Decision::Allow;
    }
    if chat && EXIT_WRAP_UP_TOOLS.contains(&pons) && crate::exit::wrapping_up(root) {
        return Decision::Allow;
    }
    if always.iter().any(|t| t == tool) {
        Decision::Allow
    } else {
        Decision::Ask
    }
}

/// The complete Pons tool decision. Denials precede grants and modes; owner
/// questions survive Full. Auto has no backend-neutral classifier, so it
/// asks wherever Ask does. Claude retains its own classifier in its settings.
pub fn decide(
    root: &Path,
    tool: &str,
    input: &Value,
    always: &[String],
    mode: ApprovalMode,
) -> Decision {
    if let Some(why) = approvals::owner_only_refusal(tool, input) {
        return Decision::Deny(why);
    }
    if rule(tool, super::general::is_general(root)) == Rule::Deny {
        return Decision::Deny(format!(
            "{tool} isn't available to the main chat; a person does that"
        ));
    }
    let name = format!("mcp__pons__{tool}");
    let decision = prompt_decision(
        root,
        &Requester::Chat {
            lanes_dir: super::lanes_dir(root),
        },
        tool,
        input,
        always,
    );
    if matches!(decision, Decision::Deny(_)) {
        return decision;
    }
    if approvals::asks_owner(tool, input) && !always.contains(&name) {
        return Decision::Ask;
    }
    match decision {
        Decision::Ask
            if mode == ApprovalMode::Full && !approvals::ASK_IN_EVERY_MODE.contains(&tool) =>
        {
            Decision::Allow
        }
        d => d,
    }
}

/// ponsd checks the launch-bound session on every call and while approvals
/// wait. Reading damaged/missing state yields no session and fails closed.
pub fn check(root: &Path, session: &str, tool: &str, input: &Value) -> Result<Decision, String> {
    let state = super::read_state(&super::chat_dir(root), root);
    require_session(&state, session)?;
    Ok(decide(
        root,
        tool,
        input,
        &state.always_allow,
        super::effective_approval_mode(&state),
    ))
}

pub(super) fn require_session(state: &super::ChatState, session: &str) -> Result<(), String> {
    let binding = if state.backend == super::ChatBackend::Codex {
        state
            .codex
            .as_ref()
            .and_then(|d| d.policy_session.as_deref())
    } else {
        state.session_id.as_deref()
    };
    if session.is_empty() || binding != Some(session) {
        return Err("Pons doesn't know this chat session (it may have ended or reset)".into());
    }
    Ok(())
}

/// Captured once by the trusted MCP launcher, never from tool arguments.
/// This is a session binding, not a sandbox: the launcher must prevent the
/// agent from starting another unrestricted server or accessing ponsd itself.
#[derive(Clone)]
pub struct Enforcement {
    root: PathBuf,
    session: String,
    actor: String,
}

tokio::task_local! {
    // Each tools/call has its own scope, including handler-specific cards
    // (protected paths/secrets) raised after the initial policy gate.
    static CALL_WAITER: (Enforcement, tokio::sync::watch::Receiver<bool>);
}

pub(super) fn current_waiter() -> Option<(Enforcement, tokio::sync::watch::Receiver<bool>)> {
    CALL_WAITER.try_with(Clone::clone).ok()
}

impl Enforcement {
    pub fn from_env(cwd: &Path, session: String) -> Result<Self, String> {
        if std::env::var_os("PONS_DOOR").is_some() {
            return Err("--enforce cannot be combined with PONS_DOOR".into());
        }
        let Some(approvals::RunContext::Chat { root }) = approvals::RunContext::current(cwd)?
        else {
            return Err(
                "Pons enforcement needs a known chat identity (PONS_CHAT), not a lane".into(),
            );
        };
        let actor = std::env::var("PONS_ACTOR").unwrap_or_default();
        let parsed = actor
            .parse::<pons_core::Actor>()
            .map_err(|e| e.to_string())?;
        if parsed.kind != pons_core::ActorKind::Agent || session.trim().is_empty() {
            return Err("Pons enforcement needs an agent actor and chat session".into());
        }
        Ok(Self {
            root,
            session,
            actor,
        })
    }

    pub async fn with_cancellation<T>(
        &self,
        cancelled: impl std::future::Future<Output = ()> + Send,
        operation: impl std::future::Future<Output = T> + Send,
    ) -> T {
        let (sender, receiver) = tokio::sync::watch::channel(false);
        let operation = CALL_WAITER.scope((self.clone(), receiver), operation);
        tokio::pin!(operation, cancelled);
        tokio::select! {
            biased;
            _ = &mut cancelled => {
                sender.send_replace(true);
                // Keep polling so a card being created can return its id and
                // close. Do not attempt to undo an already dispatched action.
                operation.await
            }
            result = &mut operation => result,
        }
    }

    pub(super) async fn ask_from_tool(
        &self,
        root: &Path,
        mut request: ApprovalRequest,
        mut cancelled: tokio::sync::watch::Receiver<bool>,
    ) -> Result<Approval, String> {
        if *cancelled.borrow() {
            return Err("Codex stopped waiting".into());
        }
        if root != self.root {
            return Err("this approval belongs to another chat than the enforced session".into());
        }
        let tool = request
            .tool
            .strip_prefix("mcp__pons__")
            .unwrap_or(&request.tool)
            .to_owned();
        request.timeout_secs = Some(approvals::timeout().as_secs_f64());
        let input = request.input.clone();
        self.request_approval(request, &tool, &input, async move {
            // A dropped sender also means the call is no longer waiting.
            let _ = cancelled.wait_for(|cancelled| *cancelled).await;
        })
        .await
    }

    async fn decision(
        &self,
        client: &mut crate::Client,
        tool: &str,
        input: &Value,
    ) -> Result<Decision, String> {
        crate::decode(
            client
                .call(
                    &self.root,
                    crate::Request::ChatToolPolicy {
                        session_id: self.session.clone(),
                        tool: tool.into(),
                        input: input.clone(),
                    },
                )
                .await?,
        )
    }

    /// No `dispatch`: neither daemon-off nor a dropped connection can fall
    /// back to local policy/approval state. Even allowed reads contact ponsd.
    pub async fn enforce(
        &self,
        tool: &str,
        input: &Value,
        cancelled: impl std::future::Future<Output = ()> + Send,
    ) -> Result<(), String> {
        let mut client = crate::Client::connect(&crate::socket_path())
            .await
            .map_err(|e| format!("Pons enforcement requires ponsd: {e}"))?;
        match self.decision(&mut client, tool, input).await? {
            Decision::Allow => return Ok(()),
            Decision::Deny(why) => return Err(why),
            Decision::Ask => {}
        }
        let name = format!("mcp__pons__{tool}");
        let mut shown = input.clone();
        if let Some(value) = shown.get_mut("value") {
            *value = "(hidden)".into();
        }
        let request = ApprovalRequest {
            category: "tool".into(),
            tool: name.clone(),
            summary: approvals::summarize(&name, &shown),
            input: shown,
            requester: "chat".into(),
            actor: Some(self.actor.clone()),
            waiter_pid: std::process::id(),
            timeout_secs: Some(approvals::timeout().as_secs_f64()),
            ..Default::default()
        };
        let approval = self
            .request_approval(request, tool, input, cancelled)
            .await?;
        if approval.status == ApprovalStatus::Allowed {
            Ok(())
        } else {
            Err(approvals::refused_message(&approval))
        }
    }

    async fn request_approval(
        &self,
        request: ApprovalRequest,
        tool: &str,
        input: &Value,
        cancelled: impl std::future::Future<Output = ()> + Send,
    ) -> Result<Approval, String> {
        let mut client = crate::Client::connect(&crate::socket_path())
            .await
            .map_err(|e| e.to_string())?;
        let approval: Approval = crate::decode(
            client
                .call(&self.root, crate::Request::ChatApprovalRequest { request })
                .await?,
        )?;
        // Do not drop approval creation on cancellation: it could already be
        // persisted with its reply in flight. Obtain its identity, then cancel.
        let waiting = async {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                if let Decision::Deny(why) = self.decision(&mut client, tool, input).await? {
                    return Err(why);
                }
                let approvals: Vec<Approval> = crate::decode(
                    client
                        .call(&self.root, crate::Request::ChatApprovals { all: true })
                        .await?,
                )?;
                let current = approvals
                    .iter()
                    .find(|a| a.id == approval.id && a.created_at == approval.created_at)
                    .ok_or("the approval disappeared")?;
                match current.status {
                    ApprovalStatus::Pending => {}
                    _ => return Ok(current.clone()),
                }
            }
        };
        tokio::pin!(cancelled);
        tokio::select! {
            biased;
            _ = &mut cancelled => {
                // A partially read polling RPC cannot share this connection.
                let mut cleanup = crate::Client::connect(&crate::socket_path()).await.map_err(|e| e.to_string())?;
                let reply = cleanup.call(&self.root, crate::Request::ChatApprovalCancel {
                    session_id: self.session.clone(),
                    id: approval.id,
                    created_at: approval.created_at,
                    waiter_pid: std::process::id(),
                }).await?;
                let _: Option<Approval> = crate::decode(reply)?;
                Err("Codex stopped waiting".into())
            }
            result = waiting => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn claude_settings_match_the_frozen_table() {
        let home = super::super::tests::temp_home();
        let repo = home.join("policy-repo");
        let general = super::super::general::ensure().unwrap();
        let table = include_str!("../../tests/fixtures/chat_tool_policy.tsv");
        for (root, column) in [(&repo, 1), (&general, 2)] {
            for mode in [ApprovalMode::Ask, ApprovalMode::Auto, ApprovalMode::Full] {
                let settings =
                    super::super::claude_settings(root, &home.join("lanes"), mode).unwrap();
                for line in table.lines().filter(|l| !l.starts_with('#')) {
                    let columns: Vec<_> = line.split('\t').collect();
                    let name = Value::String(format!("mcp__pons__{}", columns[0]));
                    for list in ["allow", "deny", "ask"] {
                        assert_eq!(
                            settings["permissions"][list]
                                .as_array()
                                .unwrap()
                                .contains(&name),
                            columns[column] == list,
                            "{name} {list} {column} {mode}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn handoff_is_allowed_to_chats_but_never_lane_agents() {
        let root = Path::new("/repo");
        let tool = "pons_chat_handoff_end";
        for mode in [ApprovalMode::Ask, ApprovalMode::Auto, ApprovalMode::Full] {
            assert_eq!(decide(root, tool, &json!({}), &[], mode), Decision::Allow);
        }
        let requester = Requester::Agent {
            lane: "worker".into(),
            lane_path: root.join("worker"),
            scope: vec![],
        };
        assert!(matches!(
            prompt_decision(
                root,
                &requester,
                tool,
                &json!({"from":"human:owner"}),
                &[format!("mcp__pons__{tool}")]
            ),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn modes_grants_and_input_checks() {
        let root = Path::new("/nowhere/policy-repo");
        for mode in [ApprovalMode::Ask, ApprovalMode::Auto, ApprovalMode::Full] {
            for tool in approvals::OWNER_ONLY
                .iter()
                .chain(approvals::CHAT_SELF_TOOLS)
                .chain(approvals::PROMPT_TOOLS)
                .chain(approvals::GENERAL_TOOLS)
            {
                let always = [format!("mcp__pons__{tool}")];
                assert!(
                    matches!(
                        decide(root, tool, &json!({}), &always, mode),
                        Decision::Deny(_)
                    ),
                    "{tool} {mode}"
                );
            }
            for tool in ["pons_status", "pons_land", "pons_note", "pons_decision_add"] {
                assert_eq!(
                    decide(root, tool, &json!({}), &[], mode),
                    Decision::Allow,
                    "{tool}"
                );
            }
            for tool in ["pons_cli_status", "outside__tool"] {
                let expected = if mode == ApprovalMode::Full {
                    Decision::Allow
                } else {
                    Decision::Ask
                };
                assert_eq!(decide(root, tool, &json!({}), &[], mode), expected);
                assert_eq!(
                    decide(
                        root,
                        tool,
                        &json!({}),
                        &[format!("mcp__pons__{tool}")],
                        mode
                    ),
                    Decision::Allow
                );
            }
            for (tool, input) in [
                ("pons_authority", json!({"set":"local"})),
                ("pons_preview_start", json!({"command":"echo hi"})),
                ("pons_lane_clone", json!({"enabled":false})),
                ("pons_secret_set", json!({"value":"secret"})),
            ] {
                assert_eq!(
                    decide(root, tool, &input, &[], mode),
                    Decision::Ask,
                    "{tool} {mode}"
                );
                assert_eq!(
                    decide(root, tool, &input, &[format!("mcp__pons__{tool}")], mode),
                    Decision::Allow
                );
            }
            assert!(matches!(
                decide(
                    root,
                    "pons_build_cache",
                    &json!({"enabled": true}),
                    &["mcp__pons__pons_build_cache".into()],
                    mode
                ),
                Decision::Deny(_)
            ));
        }
        assert_eq!(
            decide(root, "pons_sync", &json!({}), &[], ApprovalMode::Ask),
            Decision::Ask
        );
        assert_eq!(
            decide(
                root,
                "pons_sync",
                &json!({"lane":"a"}),
                &[],
                ApprovalMode::Ask
            ),
            Decision::Allow
        );
    }
}
