//! An explicit local owner's launch. No model can choose an owner, repo
//! or approval context through its independent-chat snapshot tool.
use super::*;

pub(crate) struct Launch {
    root: PathBuf,
    project: PathBuf,
    project_id: String,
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
    let mut worker = options.clone();
    worker.role = Some("worker".into());
    agents::start_bound(repo, &worker, Some(&launch)).await
}

impl Launch {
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
        checked_state(&root)?;
        let generations = (
            checkpoint::dispatch_generation(&root)?,
            checkpoint::dispatch_generation(repo)?,
        );
        Ok(Self {
            root,
            project,
            project_id,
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
        update(&self.root, |chat| {
            self.check(&repo)?;
            let receipts = &mut chat.state.worker_receipts;
            receipts.retain(|r| r.lane != *lane);
            if receipts.len() >= 16 {
                // Never evict a live or not-yet-published launch.
                let old = receipts
                    .iter()
                    .rposition(|r| {
                        agents::observed_run(&root_string(&repo), &r.lane, |run| {
                            worker_identity(&self.root, run).as_ref() == Some(&r.identity)
                        })
                        .is_some_and(|run| !run.running)
                    })
                    .ok_or("conversation worker limit reached")?;
                receipts.remove(old);
            }
            receipts.insert(
                0,
                WorkerReceipt {
                    lane: lane.clone(),
                    identity,
                },
            );
            Ok(())
        })?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
        run.change_id = Some("replacement".into());
        agents::save_run(&run).unwrap();
        assert_eq!(snapshot_for(&first), json!([]));
        registry::remove(&project).unwrap();
    }
}
