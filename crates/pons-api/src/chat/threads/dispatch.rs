//! An explicit local owner's launch. No model can choose an owner, repo
//! or approval context through its independent-chat snapshot tool.
use super::*;

const WORKER_LIMIT: usize = 4;
const BUSY: &str =
    "conversation at capacity. Wait for a worker result or a pending approval to resolve";

// Reserve only this conversation's budget. Serialize the short count and
// claim, never the wait for a human or a worker. The OS releases claims on
// process exit. A committed receipt then accounts for the running worker.
fn admit(root: &Path) -> Result<fs::File, String> {
    let dir = chat_dir(root);
    let open = |name: &str| {
        pons_platform::private::append(&dir.join(name))
            .map_err(|_| "cannot open worker capacity lock")
    };
    let gate = open("admission.lock")?;
    gate.lock().map_err(|_| "cannot check worker capacity")?;
    let mut pending = 0;
    let mut claim = None;
    for index in 0..WORKER_LIMIT {
        let file = open(&format!("admission-{index}.lock"))?;
        match file.try_lock() {
            Ok(()) if claim.is_none() => claim = Some(file),
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => pending += 1,
            Err(std::fs::TryLockError::Error(_)) => {
                return Err("cannot reserve worker capacity".into());
            }
        }
    }
    // Read after probing so a concurrent transition from claim to receipt
    // cannot be missed. A brief overlap is conservatively counted twice.
    let active = checked_state(root)?
        .worker_receipts
        .iter()
        .filter(|r| !r.delivered)
        .count();
    if pending + active >= WORKER_LIMIT {
        return Err(BUSY.into());
    }
    claim.ok_or_else(|| BUSY.into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WorkerPolicy {
    conversation: ApprovalMode,
    project: ApprovalMode,
}

impl WorkerPolicy {
    fn capture(root: &Path, repo: &Path) -> Result<Self, String> {
        let conversation = checked_state(root)?.approval_mode;
        let project = if chat_dir(repo)
            .join("chat.json")
            .try_exists()
            .map_err(|_| "cannot check project permissions")?
        {
            checked_state(repo)?.approval_mode
        } else {
            None
        };
        let default = if conversation.is_none() || project.is_none() {
            pons_core::agent_settings::load(None)
                .map_err(|_| "cannot verify default worker permissions")?
                .approval_mode
        } else {
            ApprovalMode::Ask
        };
        Ok(Self {
            conversation: conversation.unwrap_or(default),
            project: project.unwrap_or(default),
        })
    }

    fn mode(self) -> ApprovalMode {
        if self.conversation == ApprovalMode::Ask || self.project == ApprovalMode::Ask {
            ApprovalMode::Ask
        } else {
            ApprovalMode::Auto
        }
    }
}

pub(crate) struct Launch {
    root: PathBuf,
    project: PathBuf,
    project_id: String,
    binding: Option<Binding>,
    policy: WorkerPolicy,
    generations: (Option<String>, Option<String>),
}

pub async fn start_worker(
    repo: &Path,
    thread_id: &str,
    options: &agents::AgentStartOptions,
) -> Result<agents::AgentRun, String> {
    if approvals::in_run() || tool_policy::current_waiter().is_some() {
        return Err("only the local owner can assign a conversation worker".into());
    }
    if options.queue
        || options.without_sandbox
        || options.role.as_deref().is_some_and(|role| role != "worker")
        || !options.exclusive
        || options.scope.is_empty()
        || options.scope.iter().any(|p| p.trim().is_empty())
    {
        return Err(
            "conversation workers need an immediate worker launch with exclusive scope".into(),
        );
    }
    let launch = Launch::capture(repo, thread_id)?;
    let _slot = admit(&launch.root)?;
    let _permit = schedule::acquire(&launch.root, || launch.check(repo)).await?;
    let mut worker = options.clone();
    worker.role = Some("worker".into());
    agents::start_bound(repo, &worker, Some(&launch)).await
}

impl Launch {
    pub(crate) fn worker_mode(&self) -> ApprovalMode {
        self.policy.mode()
    }

    fn capture(repo: &Path, thread_id: &str) -> Result<Self, String> {
        let project = repo.to_owned();
        let name = root_string(repo);
        if !has_checkout_marker(repo)
            || registered(&name)? != name
            || pons_engine::find_root(repo).ok().as_deref() != Some(repo)
        {
            return Err("the exact registered Pons checkout is required".into());
        }
        let project_id = pons_core::config::RepoConfig::load(&repo.join(".pons/config.toml"))
            .map_err(|_| "project configuration unavailable")?
            .repo_id;
        if project_id.is_empty() {
            return Err("project identity unavailable".into());
        }
        let base = registry::pons_home().join("threads");
        let records: Vec<Record> = serde_json::from_slice(
            &fs::read(base.join("catalog.json")).map_err(|_| "catalog unavailable")?,
        )
        .map_err(|_| "invalid catalog")?;
        let record = records
            .iter()
            .find(|r| r.thread.thread_id == thread_id)
            .filter(|r| {
                r.legacy_root.is_none()
                    && r.pending_send.is_none()
                    && !r.thread.archived
                    && r.thread.repo.as_deref() == Some(&name)
            })
            .ok_or("select an active independent conversation connected to this checkout")?;
        let root = record.root(&base);
        if !workspace(&root) || !root.is_dir() {
            return Err("conversation unavailable".into());
        }
        let policy = WorkerPolicy::capture(&root, repo)?;
        let generations = (
            checkpoint::dispatch_generation(&root)?,
            checkpoint::dispatch_generation(repo)?,
        );
        Ok(Self {
            root,
            project,
            project_id,
            binding: None,
            policy,
            generations,
        })
    }

    pub(crate) fn check(&self, repo: &Path) -> Result<(), String> {
        let id = self
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("invalid conversation")?;
        let current = Self::capture(repo, id)?;
        if let Some(binding) = &self.binding {
            binding.check(&checked_state(&self.root)?)?;
        }
        if self.policy != current.policy {
            return Err(
                "worker permissions changed. Request a fresh review before starting".into(),
            );
        }
        if repo != self.project
            || current.project_id != self.project_id
            || current.generations != self.generations
        {
            return Err("conversation or project changed before launch".into());
        }
        Ok(())
    }

    // Called under the worker slot lock, before creating the process. A
    // failed spawn cannot attach a future run with a different random ID.
    pub(crate) fn reserve(&self, view: &pons_engine::LaneView) -> Result<Option<String>, String> {
        let repo = pons_engine::find_root(Path::new(&view.lane.path)).map_err(|e| e.to_string())?;
        self.check(&repo)?;
        let id = format!("thread-v1-{}", new_session_id());
        let lane = &view.lane.name;
        let identity = identity(
            &self.root,
            &root_string(&repo),
            lane,
            &view.lane.change_id,
            &id,
        );
        let save_receipt = || {
            update(&self.root, |chat| {
                self.check(&repo)?;
                let receipts = &mut chat.state.worker_receipts;
                if self.binding.is_some()
                    && receipts.iter().filter(|r| !r.delivered).count() >= WORKER_LIMIT
                {
                    return Err(BUSY.into());
                }
                receipts.retain(|r| r.lane != *lane);
                if receipts.len() >= 16 {
                    // Never evict a live or not-yet-published launch.
                    let old = receipts
                        .iter()
                        .rposition(|r| r.delivered)
                        .ok_or("conversation worker limit reached")?;
                    receipts.remove(old);
                }
                receipts.insert(
                    0,
                    WorkerReceipt {
                        delivered: false,
                        lane: lane.clone(),
                        identity,
                    },
                );
                Ok(())
            })
            .map(|_| ())
        };
        returns::reserve(
            &id,
            self.root
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("invalid owner")?,
            lane,
            save_receipt,
        )?;
        Ok(Some(id))
    }
}

fn identity(root: &Path, repo: &str, lane: &str, change: &str, id: &str) -> String {
    fingerprint(&json!([root_string(root), repo, lane, change, id]).to_string())
}

pub(crate) fn independent(run: &agents::AgentRun) -> bool {
    run.id.starts_with("thread-v1-")
}

pub(super) fn receipt(root: &Path, run: &agents::AgentRun) -> Option<String> {
    let change = run.change_id.as_deref()?;
    (independent(run) && !change.is_empty() && !run.lane.is_empty())
        .then(|| identity(root, &run.repo, &run.lane, change, &run.id))
}

struct Binding {
    session: String,
    turn: u64,
    deadline: i64,
    cancelled: tokio::sync::watch::Receiver<bool>,
}

impl Binding {
    fn check(&self, state: &ChatState) -> Result<(), String> {
        if *self.cancelled.borrow()
            || self.cancelled.has_changed().is_err()
            || now_ms() >= self.deadline
            || active_turn(state, &self.session)? != self.turn
        {
            return Err("delegation expired or cancelled".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    op: String,
    task: String,
    scope: Vec<String>,
}

impl Proposal {
    fn parse(input: Value) -> Result<Self, String> {
        let mut proposal: Self =
            serde_json::from_value(input).map_err(|_| "expected delegate, task and scope")?;
        let valid = |s: &str| {
            !s.is_empty()
                && s.len() <= 180
                && s.split('/').all(|part| {
                    !part.is_empty()
                        && !part.starts_with('.')
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
                })
        };
        if proposal.op != "delegate"
            || proposal.task.trim().is_empty()
            || proposal.task.len() > 1200
            || proposal.task.chars().any(char::is_control)
            || !(1..=8).contains(&proposal.scope.len())
            || !proposal.scope.iter().all(|s| valid(s))
        {
            return Err("provide a short task and one to eight relative file paths outside hidden directories".into());
        }
        proposal.scope.sort();
        proposal.scope.dedup();
        Ok(proposal)
    }
}

// Hold through approval and publication. Different MCP processes may serve
// the same turn. Never share the winning waiter's card or its one-use grant.
// Keep the inode stable across retries. The OS releases it on process exit.
fn claim_proposal(root: &Path, key: &str) -> Result<Option<fs::File>, String> {
    let path = chat_dir(root).join(format!("delegate-{key}.lock"));
    let file = pons_platform::private::append(&path)
        .map_err(|_| "cannot open the conversation delegation lock")?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(_)) => Err("cannot lock the conversation proposal".into()),
    }
}

/// The model can supply a comparison value, never a path, repo or command.
pub(in crate::chat) async fn project_check(
    root: &Path,
    session: &str,
    expected: Option<&str>,
) -> Result<Value, String> {
    let record = own_record(root)?;
    let state = active_state(root, session).await?;
    let turn = active_turn(&state, session)?;
    let repo = Path::new(
        record
            .thread
            .repo
            .as_deref()
            .ok_or("connect a repository first")?,
    );
    let launch = Launch::capture(repo, &record.thread.thread_id)?;
    let mode = launch.worker_mode();
    if launch.root != root
        || !matches!(
            tool_policy::decide(repo, "pons_status", &json!({}), &[], mode),
            approvals::Decision::Allow
        )
    {
        return Err("local project status is not allowed".into());
    }
    let head = preflight::revision(repo).ok();
    let comparison = match (expected, head.as_deref()) {
        (None, _) => "not_requested",
        (Some(_), None) => "unknown",
        (Some(want), Some(actual)) if want.eq_ignore_ascii_case(actual) => "matches_head",
        _ => "mismatch",
    };
    launch.check(repo)?;
    if active_turn(&checked_state(root)?, session)? != turn {
        return Err("conversation turn changed".into());
    }
    Ok(
        json!({"source":"local_git_head","revision":head,"comparison":comparison,
        "worker_mode":approval_mode_label(mode),"worker_start":"owner_approval",
        "changes_allowed":false,"rule":"read_only_project_status"}),
    )
}

pub(in crate::chat) async fn delegate(
    root: &Path,
    session: &str,
    input: Value,
) -> Result<Value, String> {
    let proposal = Proposal::parse(input)?;
    if !workspace(root) {
        return Err("expected independent conversation".into());
    }
    let (_, cancelled) = tool_policy::current_waiter().ok_or("missing enforced caller")?;
    let state = active_state(root, session).await?;
    let turn = active_turn(&state, session)?;
    let id = root
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid conversation")?;
    let records: Vec<Record> = serde_json::from_slice(
        &fs::read(registry::pons_home().join("threads/catalog.json"))
            .map_err(|_| "catalog unavailable")?,
    )
    .map_err(|_| "invalid catalog")?;
    let repo = records
        .into_iter()
        .find(|r| r.thread.thread_id == id)
        .and_then(|r| r.thread.repo)
        .ok_or("connect a repository first")?;
    let project = Path::new(&repo);
    let mut launch = Launch::capture(project, id)?;
    let Proposal { scope, task, .. } = proposal;
    let key = fingerprint(&json!([id, session, turn, repo, scope, task]).to_string());
    let lane = format!("work-{}", &key[..20]);
    let Some(_claim) = claim_proposal(root, &key)? else {
        return Ok(json!({"status":"already_pending"}));
    };
    // The prior waiter could have finished since the initial session read.
    let state = checked_state(root)?;
    if active_turn(&state, session)? != turn {
        return Err("delegation turn changed".into());
    }
    launch.check(project)?;
    if let Some(receipt) = state.worker_receipts.iter().find(|r| r.lane == lane) {
        if agents::observed_run(&repo, &lane, |run| {
            run.repo == repo
                && run.lane == lane
                && worker_identity(root, run).as_ref() == Some(&receipt.identity)
        })
        .is_none()
        {
            return Err(
                "previous launch outcome is uncertain. Check the conversation before retrying."
                    .into(),
            );
        }
        return Ok(json!({"status":"already_dispatched"}));
    }
    let input = json!({"task":task,"scope":scope,"repo":repo,"lane":lane,"exclusive":true});
    let matches_proposal = |a: &approvals::Approval| {
        a.turn == Some(turn)
            && a.tool == "pons_delegate"
            && a.requester == "chat"
            && a.input == input
    };
    if state
        .approvals
        .iter()
        .any(|a| matches_proposal(a) && a.status == approvals::ApprovalStatus::Denied)
    {
        return Err("the owner denied this delegation for the current turn".into());
    }
    if approvals::pending(&state).iter().any(matches_proposal) {
        return Ok(json!({"status":"already_pending"}));
    }
    let _slot = admit(root)?;
    let mode = approval_mode_label(launch.worker_mode());
    let approval = approvals::ask(
        &approvals::RunContext::Chat {
            root: root.to_owned(),
        },
        approvals::ApprovalRequest {
            category: "tool".into(),
            tool: "pons_delegate".into(),
            summary: format!(
                "Start one worker in {repo} with {mode} permissions. The worker may edit {}. Requested task — {task}",
                scope.join(", ")
            ),
            input: input.clone(),
            ..Default::default()
        },
    )
    .await?;
    launch.binding = Some(Binding {
        turn,
        session: session.into(),
        deadline: approval.expires_at,
        cancelled,
    });
    let _permit = schedule::acquire(root, || launch.check(project)).await?;
    launch.check(project)?;
    update(root, |chat| {
        let current = chat
            .state
            .approvals
            .iter_mut()
            .find(|a| a.id == approval.id)
            .ok_or("delegation no longer pending")?;
        if current != &approval
            || current.status != approvals::ApprovalStatus::Allowed
            || current.turn != Some(turn)
            || current.input != input
            || current.tool != "pons_delegate"
            || current.waiter_pid != std::process::id()
            || current.used_at.is_some()
        {
            return Err("delegation was denied or changed".into());
        }
        current.used_at = Some(now_ms());
        Ok(())
    })?;
    let options = agents::AgentStartOptions {
        task,
        lane,
        scope,
        exclusive: true,
        role: Some("worker".into()),
        ..Default::default()
    };
    agents::start_bound(project, &options, Some(&launch))
        .await
        .map_err(|_| "worker launch not confirmed. Check the conversation before retrying.")?;
    Ok(json!({"status":"started"}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_policy_never_inherits_full_or_exceeds_either_ask_setting() {
        use ApprovalMode::*;
        for conversation in [Ask, Auto, Full] {
            for project in [Ask, Auto, Full] {
                let policy = WorkerPolicy {
                    conversation,
                    project,
                };
                assert_eq!(
                    policy.mode(),
                    if conversation == Ask || project == Ask {
                        Ask
                    } else {
                        Auto
                    }
                );
            }
        }
    }

    #[test]
    fn pending_admissions_and_live_receipts_share_only_their_own_budget() {
        let _guard = super::super::super::tests::general_lock();
        let home = super::super::super::tests::temp_home();
        let first = home.join(new_session_id());
        let other = home.join(new_session_id());
        for root in [&first, &other] {
            update(root, |_| Ok(())).unwrap();
        }
        let mut claims: Vec<_> = (0..WORKER_LIMIT).map(|_| admit(&first).unwrap()).collect();
        assert_eq!(admit(&first).unwrap_err(), BUSY);
        assert!(admit(&other).is_ok());
        update(&first, |chat| {
            chat.state.worker_receipts.push(WorkerReceipt {
                identity: "active".into(),
                lane: "active".into(),
                delivered: false,
            });
            Ok(())
        })
        .unwrap();
        claims.pop();
        assert_eq!(admit(&first).unwrap_err(), BUSY);
        update(&first, |chat| {
            chat.state.worker_receipts[0].delivered = true;
            Ok(())
        })
        .unwrap();
        assert!(admit(&first).is_ok());
    }

    #[test]
    fn duplicate_proposals_do_not_block_other_tasks_or_conversations() {
        let _guard = super::super::super::tests::general_lock();
        let home = super::super::super::tests::temp_home();
        let a = home.join(new_session_id());
        let b = home.join(new_session_id());
        for root in [&a, &b] {
            fs::create_dir_all(chat_dir(root)).unwrap();
        }
        let claim = claim_proposal(&a, "first").unwrap().unwrap();
        assert!(claim_proposal(&a, "first").unwrap().is_none());
        assert!(claim_proposal(&a, "second").unwrap().is_some());
        assert!(claim_proposal(&b, "first").unwrap().is_some());
        drop(claim);
        assert!(claim_proposal(&a, "first").unwrap().is_some());
    }

    #[test]
    fn proposals_cannot_select_authority_or_broaden_scope() {
        let request = json!({"op":"delegate","task":"Add a test","scope":["src/a.rs","src/a.rs"]});
        assert_eq!(
            Proposal::parse(request.clone()).unwrap().scope,
            vec!["src/a.rs"]
        );
        for field in [
            "thread_id",
            "lane",
            "agent",
            "repo",
            "role",
            "without_sandbox",
            "actor",
            "cursor",
        ] {
            let mut input = request.clone();
            input[field] = json!("override");
            assert!(Proposal::parse(input).is_err());
        }
        for path in [
            "/abs",
            "../outside",
            ".git/config",
            "src/**",
            "src//test",
            "src/.env",
            "src/../test",
            "",
        ] {
            let mut input = request.clone();
            input["scope"] = json!([path]);
            assert!(Proposal::parse(input).is_err());
        }
    }

    #[test]
    fn same_checkout_receipts_are_private_to_the_assigning_conversation() {
        let _guard = super::super::super::tests::general_lock();
        super::super::super::tests::temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let project = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        fs::create_dir(project.join(".git")).unwrap();
        let repo = registry::add(&project, Some("AssignedWorker"))
            .unwrap()
            .path;
        let create = || {
            serve(Operation::Create {
                request_id: new_session_id(),
                repo: Some(repo.clone()),
                message: None,
            })
            .unwrap()["thread_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let first = create();
        let second = create();
        let workspace_for = |id: &str| registry::pons_home().join("threads").join(id);
        let root = workspace_for(&first);
        let mut run:agents::AgentRun=serde_json::from_value(json!({
            "repo":repo,"lane":"private-lane","lane_path":"private","agent":"codex","task":"private",
            "log":root.join("private.log"),"pid":2147483646,"ended_at":2,"exit_code":0,"started_at":1,
            "id":format!("thread-v1-{}",new_session_id()),"change_id":"original"
        })).unwrap();
        fs::create_dir_all(agents::agents_dir()).unwrap();
        agents::save_run(&run).unwrap();
        let snapshot_for = |id: &str| {
            serve(Operation::Snapshot {
                thread_id: id.to_owned(),
                cursor: None,
            })
            .unwrap()["workers"]
                .clone()
        };
        assert_eq!(snapshot_for(&first), json!([]));
        assert!(worker_identity(&project, &run).is_none());
        let key = identity(&root, &repo, &run.lane, "original", &run.id);
        // Even a copied receipt cannot transfer visibility or stop rights.
        for id in [&first, &second] {
            update(&workspace_for(id), |chat| {
                remember_worker(&mut chat.state, &run, key.clone());
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(snapshot_for(&first)[0]["worker_id"], key);
        assert_eq!(snapshot_for(&second), json!([]));
        assert!(
            serve(Operation::StopWorker {
                thread_id: second.clone(),
                worker_id: key
            })
            .is_err()
        );
        update(&root, |chat| {
            chat.state.session_id = Some("bound".into());
            chat.state.running = Some(
                serde_json::from_value(json!({
                    "turn":1,"pid":2147483646,"started_at":1,"messages":[1],
                    "session_id":"bound","resumed":false
                }))
                .unwrap(),
            );
            Ok(())
        })
        .unwrap();
        let read = |cursor: Option<&str>| own_snapshot(&root, "bound", cursor).unwrap();
        let before = read(None);
        assert_eq!(before["worker_status"]["succeeded"], 1);
        let cursor = before["cursor"].as_str();
        assert_eq!(read(cursor)["unchanged"], true);
        run.exit_code = Some(9);
        agents::save_run(&run).unwrap();
        let after = read(cursor);
        assert_eq!(after["worker_status"]["failed"], 1);
        assert_eq!(after["worker_status"]["finished"], 1);
        assert_ne!(before["cursor"], after["cursor"]);
        for private in ["private-lane", "exit_code", "worker_id", &repo, &run.id] {
            assert!(!after.to_string().contains(private));
        }
        run.change_id = Some("replacement".into());
        agents::save_run(&run).unwrap();
        assert_eq!(snapshot_for(&first), json!([]));
        assert_eq!(read(None)["worker_status"], "unknown");
        update(&root, |chat| {
            chat.state.running = None;
            Ok(())
        })
        .unwrap();
        registry::remove(&project).unwrap();
    }
}
