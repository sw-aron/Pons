//! Local conversation catalog. Only the local owner transport may enumerate it.
//! Repository association is metadata, never the storage key or a permission.
use super::*;
use pons_core::registry;
use sha2::{Digest, Sha256};
use std::fs;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Create {
        request_id: String,
        repo: Option<String>,
        message: Option<String>,
    },
    List,
    Open {
        thread_id: String,
    },
    Connect {
        thread_id: String,
        repo: String,
    },
    Rename {
        thread_id: String,
        title: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Thread {
    thread_id: String,
    title: String,
    repo: Option<String>,
    created_ms: i64,
}

#[derive(Serialize, Deserialize)]
struct Record {
    thread: Thread,
    // Keep only a fingerprint of the original arguments, even after rename/connect.
    creation: Option<(String, String)>,
    // Existing histories retain their storage and all pending work in place.
    legacy_root: Option<PathBuf>,
}

impl Record {
    fn root(&self, base: &Path) -> PathBuf {
        self.legacy_root
            .clone()
            .unwrap_or_else(|| base.join(&self.thread.thread_id))
    }
}

fn fingerprint(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn persist(path: &Path, records: &[Record]) -> Result<(), String> {
    let bytes = serde_json::to_vec(records).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("tmp");
    pons_platform::private::write(&tmp, bytes).map_err(|e| e.to_string())?;
    fs::rename(tmp, path).map_err(|e| e.to_string())
}

fn registered(name: &str) -> Result<String, String> {
    let repos = registry::list().map_err(|e| e.to_string())?;
    let mut hits = repos.iter().filter(|r| r.path == name || r.name == name);
    let root = hits.next().ok_or("unknown repository")?;
    if hits.next().is_some() {
        return Err("ambiguous repository, use its registered path".into());
    }
    Ok(root.path.clone())
}

fn import(records: &mut Vec<Record>, root: PathBuf, title: String, repo: Option<String>) {
    if records
        .iter()
        .any(|r| r.legacy_root.as_ref() == Some(&root))
    {
        return;
    }
    let dir = chat_dir(&root);
    if !dir.join("chat.json").is_file() {
        return;
    }
    let state = read_state(&dir, &root);
    if state.repo != root_string(&root) {
        return;
    }
    records.push(Record {
        thread: Thread {
            thread_id: new_session_id(),
            title,
            repo,
            created_ms: state.created_at.saturating_mul(1000),
        },
        creation: None,
        legacy_root: Some(root),
    });
}

pub fn serve(op: Operation) -> Result<Value, String> {
    let base = registry::pons_home().join("threads");
    fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(base.join("catalog.lock"))
        .map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let path = base.join("catalog.json");
    let mut records: Vec<Record> = match fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|e| format!("reading thread catalog: {e}"))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.to_string()),
    };
    if matches!(op, Operation::List) {
        let before = records.len();
        import(
            &mut records,
            pons_platform::paths::canonicalize(general::dir()).unwrap_or_else(|_| general::dir()),
            "Earlier conversations".into(),
            None,
        );
        for r in registry::list().map_err(|e| e.to_string())? {
            import(&mut records, PathBuf::from(&r.path), r.name, Some(r.path));
        }
        if before != records.len() {
            persist(&path, &records)?
        }
        records.sort_by_key(|r| std::cmp::Reverse(r.thread.created_ms));
        return Ok(json!(records.iter().map(|r| &r.thread).collect::<Vec<_>>()));
    }
    if let Operation::Create {
        request_id,
        repo,
        message,
    } = op
    {
        if request_id.trim().is_empty() || request_id.len() > 256 {
            return Err("provide a stable creation request ID".into());
        }
        let key = fingerprint(&request_id);
        let args = fingerprint(&json!([repo, message]).to_string());
        for r in &records {
            if let Some((id, original)) = &r.creation
                && id == &key
            {
                if original != &args {
                    return Err("creation request already used with different arguments".into());
                }
                return Ok(json!(r.thread));
            }
        }
        let repo = repo.as_deref().map(registered).transpose()?;
        let text = message.as_deref().unwrap_or("").trim();
        let title = if text.is_empty() {
            "New chat".into()
        } else {
            text.split_whitespace()
                .take(9)
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(64)
                .collect()
        };
        let record = Record {
            thread: Thread {
                thread_id: new_session_id(),
                title,
                repo,
                created_ms: now_ms(),
            },
            creation: Some((key, args)),
            legacy_root: None,
        };
        let root = record.root(&base);
        fs::create_dir(&root).map_err(|e| e.to_string())?;
        if chat_dir(&root).exists() {
            return Err("conversation storage already exists".into());
        }
        // Publish only after the opening message and queue have committed.
        if text.is_empty() {
            open(&root, None)?;
        } else {
            send(
                &root,
                &ChatSendOptions {
                    text: text.into(),
                    ..Default::default()
                },
            )?;
        }
        let result = json!(record.thread);
        records.push(record);
        persist(&path, &records)?;
        return Ok(result);
    }
    let id = match &op {
        Operation::Open { thread_id }
        | Operation::Rename { thread_id, .. }
        | Operation::Connect { thread_id, .. } => thread_id,
        _ => unreachable!(),
    };
    let record = records
        .iter_mut()
        .find(|r| &r.thread.thread_id == id)
        .ok_or("unknown conversation")?;
    match op {
        Operation::Open { .. } => {
            let root = record.root(&base);
            let thread = record.thread.clone();
            drop(lock);
            return Ok(json!({"thread":thread,"log":log(&root,None,Some(200),None,None)}));
        }
        Operation::Connect { repo, .. } => {
            if record.legacy_root.is_some() {
                return Err("cannot rebind a legacy workspace".into());
            }
            let path = registered(&repo)?;
            if record.thread.repo.as_ref().is_some_and(|old| old != &path) {
                return Err("already connected to a different repository".into());
            }
            record.thread.repo = Some(path);
        }
        Operation::Rename { title, .. } => {
            if title.trim().is_empty() || title.len() > 1024 {
                return Err("invalid title".into());
            }
            record.thread.title = title;
        }
        _ => unreachable!(),
    }
    let result = json!(record.thread);
    persist(&path, &records)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_retries_and_same_repo_isolation() {
        let _guard = super::super::tests::general_lock();
        super::super::tests::temp_home();
        let repo = tempfile::tempdir().unwrap();
        let path = registry::add(repo.path(), None).unwrap().path;
        let create = Operation::Create {
            request_id: new_session_id(),
            repo: None,
            message: Some("private-alpha".into()),
        };
        let retry = create.clone();
        let other = std::thread::spawn(move || serve(retry).unwrap());
        let a = serve(create.clone()).unwrap();
        assert_eq!(a, other.join().unwrap());
        let thread_id = a["thread_id"].as_str().unwrap().to_owned();
        serve(Operation::Connect {
            thread_id: thread_id.clone(),
            repo: path.clone(),
        })
        .unwrap();
        let title = "Chat: exact title ";
        serve(Operation::Rename {
            thread_id: thread_id.clone(),
            title: title.into(),
        })
        .unwrap();
        assert_eq!(serve(create.clone()).unwrap()["title"], title);
        let mut conflict = create;
        if let Operation::Create { message, .. } = &mut conflict {
            *message = Some("another opening".into());
        }
        assert!(serve(conflict).is_err());
        let b = serve(Operation::Create {
            request_id: new_session_id(),
            repo: Some(path),
            message: Some("private-beta".into()),
        })
        .unwrap();
        assert_ne!(a["thread_id"], b["thread_id"]);
        for (id, yes, no) in [
            (thread_id, "private-alpha", "private-beta"),
            (
                b["thread_id"].as_str().unwrap().into(),
                "private-beta",
                "private-alpha",
            ),
        ] {
            let view = serve(Operation::Open { thread_id: id }).unwrap();
            assert_eq!(view["log"]["entries"].as_array().unwrap().len(), 1);
            assert!(view["log"].to_string().contains(yes));
            assert!(!view.to_string().contains(no));
        }
        assert!(
            serve(Operation::Open {
                thread_id: "../general".into()
            })
            .is_err()
        );
        registry::remove(repo.path()).unwrap();
    }

    #[test]
    fn discovery_keeps_the_legacy_queue_and_files_in_place() {
        let _guard = super::super::tests::general_lock();
        super::super::tests::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let path = registry::add(&root, None).unwrap().path;
        send(
            &root,
            &ChatSendOptions {
                text: "earlier project".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let file = chat_dir(&root).join("chat.json");
        let before = fs::read(&file).unwrap();
        let find = || {
            serve(Operation::List)
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["repo"] == path)
                .unwrap()["thread_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let thread_id = find();
        assert_eq!(find(), thread_id);
        let view = serve(Operation::Open { thread_id }).unwrap();
        assert_eq!(view["log"]["status"]["queued"], 1);
        assert!(
            view["log"]["entries"]
                .to_string()
                .contains("earlier project")
        );
        assert_eq!(before, fs::read(file).unwrap());
        registry::remove(&root).unwrap();
    }
}
