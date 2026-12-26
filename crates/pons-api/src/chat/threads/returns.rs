//! Small private outbox. Its only routing hint is a conversation ID and lane.
//! The locked worker slot and the conversation's own receipt are authoritative.
use super::*;

fn outbox() -> PathBuf {
    registry::pons_home().join("threads/worker-returns")
}

pub(super) fn observe(id: &str, thread: &str, lane: &str) -> Result<(), String> {
    fs::create_dir_all(outbox()).map_err(|e| e.to_string())?;
    pons_platform::private::write(
        &outbox().join(fingerprint(id)),
        json!([thread, lane]).to_string(),
    )
    .map_err(|e| e.to_string())
}

// The caller owns the worker slot and has not yet attempted a spawn.
// A failed route must never count against the chat's pending worker limit.
pub(super) fn reserve(
    id: &str,
    thread: &str,
    lane: &str,
    save_receipt: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    observe(id, thread, lane)?;
    let result = save_receipt();
    if result.is_err() {
        let _ = fs::remove_file(outbox().join(fingerprint(id)));
    }
    result
}

fn owner(path: &Path) -> Result<(PathBuf, String, String), String> {
    let (thread, lane): (String, String) =
        serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let base = registry::pons_home().join("threads");
    let records: Vec<Record> =
        serde_json::from_slice(&fs::read(base.join("catalog.json")).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let record = records
        .into_iter()
        .find(|r| {
            r.thread.thread_id == thread && r.legacy_root.is_none() && r.pending_send.is_none()
        })
        .ok_or("return owner unavailable")?;
    let root = record.root(&base);
    let repo = record.thread.repo.ok_or("missing checkout")?;
    if !workspace(&root) || registered(&repo)? != repo || !has_checkout_marker(Path::new(&repo)) {
        return Err("checkout unavailable".into());
    }
    Ok((root, repo, lane))
}

// Process creation conclusively failed. No run exists to return a result.
pub(crate) fn abandon(id: &str) {
    let path = outbox().join(fingerprint(id));
    let Ok((root, _, lane)) = owner(&path) else {
        return;
    };
    // The spawning caller still owns the lane slot.
    if update(&root, |chat| {
        checked_state(&root)?;
        chat.state.worker_receipts.retain(|r| r.lane != lane);
        Ok(())
    })
    .is_ok()
    {
        let _ = fs::remove_file(path);
    }
}

/// The caller holds the worker slot, so its log cannot be replaced.
pub(crate) fn deliver(run: &agents::AgentRun) -> Result<(), String> {
    if !independent(run) || run.running {
        return Ok(());
    }
    let path = outbox().join(fingerprint(&run.id));
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    let (root, repo, lane) = owner(&path)?;
    if run.lane != lane {
        return Err("worker lane changed".into());
    }
    let key = worker_identity(&root, run).ok_or("invalid worker identity")?;
    let owns = |state: &ChatState| {
        state.repo == root_string(&root)
            && run.repo == repo
            && state
                .worker_receipts
                .iter()
                .any(|r| r.lane == run.lane && r.identity == key)
    };
    if !owns(&checked_state(&root)?) {
        return Err("worker receipt unavailable".into());
    }
    let status = match run.exit_code {
        Some(0) => "finished".to_string(),
        Some(code) => format!("exited with code {code}"),
        None => "stopped without a confirmed exit code".to_string(),
    };
    let mut text = format!("Worker {} {status}.", run.lane);
    if let Some(answer) = agents::worker_answer(run) {
        text.push('\n');
        text.extend(answer.chars().take(4000));
        if answer.chars().nth(4000).is_some() {
            text.push('…');
        }
    }
    update(&root, |chat| {
        if !owns(&chat.state) {
            return Err("worker owner changed".into());
        }
        let receipt = chat
            .state
            .worker_receipts
            .iter_mut()
            .find(|r| r.identity == key)
            .ok_or("missing receipt")?;
        if !receipt.delivered {
            receipt.delivered = true;
            chat.push(None, None, ChatEntryKind::Notice { text });
        }
        Ok(())
    })?;
    fs::remove_file(path).map_err(|e| e.to_string())
}

/// No transcript scans, provider calls or project wakeups. Retry on restart.
pub fn poll_returns() {
    let Ok(entries) = fs::read_dir(outbox()) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok((root, repo, lane)) = owner(&path) else {
            continue;
        };
        let Ok(state) = checked_state(&root) else {
            continue;
        };
        for r in state
            .worker_receipts
            .iter()
            .take(16)
            .filter(|r| r.lane == lane)
        {
            if let Some(run) = agents::observed_run(&repo, &r.lane, |run| {
                run.repo == repo
                    && run.lane == r.lane
                    && path == outbox().join(fingerprint(&run.id))
                    && worker_identity(&root, run).as_ref() == Some(&r.identity)
            }) && !run.running
            {
                let _ = agents::return_finished(&run);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_route_cannot_consume_a_worker_slot() {
        let _guard = super::super::super::tests::general_lock();
        super::super::super::tests::temp_home();
        let id = new_session_id();
        let blocked = outbox().join(fingerprint(&id));
        fs::create_dir_all(&blocked).unwrap();
        let result = reserve(&id, "thread", "lane", || panic!("saved without a route"));
        assert!(result.is_err());
        fs::remove_dir(blocked).unwrap();
    }

    #[test]
    fn failed_receipt_save_removes_only_the_new_route() {
        let _guard = super::super::super::tests::general_lock();
        super::super::super::tests::temp_home();
        let other = new_session_id();
        let id = new_session_id();
        let previous = outbox().join(fingerprint(&other));
        let pending = outbox().join(fingerprint(&id));
        reserve(&other, "thread", "existing", || Ok(())).unwrap();
        let result = reserve(&id, "thread", "new", || {
            assert!(pending.exists());
            Err("save failed".into())
        });
        assert_eq!(result.unwrap_err(), "save failed");
        assert!(!pending.exists());
        assert!(previous.exists());
        fs::remove_file(previous).unwrap();
    }

    #[test]
    fn result_survives_replay_and_rejects_misdirected_outbox_entry() {
        let _guard = super::super::super::tests::general_lock();
        super::super::super::tests::temp_home();
        let tmp = tempfile::tempdir().unwrap();
        let project = pons_platform::paths::canonicalize(tmp.path()).unwrap();
        fs::create_dir(project.join(".git")).unwrap();
        let repo = registry::add(&project, Some("WorkerReturnFixture"))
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
        let other = create();
        let root = registry::pons_home().join("threads").join(&first);
        let lane = "specific";
        let id = format!("thread-v1-{}", new_session_id());
        let file = agents::agents_dir().join(format!("{}.log", agents::key(&repo, lane)));
        fs::create_dir_all(agents::agents_dir()).unwrap();
        fs::write(
            &file,
            "private stderr\n{\"type\":\"result\",\"result\":\"verified answer\"}\n",
        )
        .unwrap();
        let run: agents::AgentRun = serde_json::from_value(json!({
            "repo":repo,"lane":lane,"lane_path":"private","agent":"claude","task":"private",
            "log":file,"pid":2147483646,"ended_at":2,"exit_code":0,"started_at":1,
            "id":id,"change_id":"original"
        }))
        .unwrap();
        agents::save_run(&run).unwrap();
        update(&root, |chat| {
            chat.state.worker_receipts.push(WorkerReceipt {
                lane: lane.into(),
                identity: worker_identity(&root, &run).unwrap(),
                delivered: false,
            });
            Ok(())
        })
        .unwrap();
        let entries = |thread_id: &str| {
            serve(Operation::Open {
                thread_id: thread_id.into(),
                since: None,
            })
            .unwrap()["log"]["entries"]
                .to_string()
        };
        observe(&id, &other, lane).unwrap();
        assert!(deliver(&run).is_err());
        assert!(!entries(&other).contains("verified answer"));
        for _ in 0..2 {
            observe(&id, &first, lane).unwrap();
            deliver(&run).unwrap();
        }
        let log = entries(&first);
        assert_eq!(log.matches("verified answer").count(), 1);
        assert!(!log.contains("private stderr"));
        assert!(checked_state(&root).unwrap().queue.is_empty());
        registry::remove(&project).unwrap();
    }
}
