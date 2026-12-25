//! Private outbox for the independent completion watcher. Only events that
//! passed selection are stored. Never reconstruct a backlog from agent logs.
use std::io;
use std::path::{Path, PathBuf};

use pons_core::notify::{Notification, NotifyKind};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Pending {
    run: String,
    window: i64,
    notification: Notification,
}

fn path(root: &Path) -> PathBuf {
    pons_api::chat::chat_dir(root).join("pending-completions.json")
}

pub(super) fn save(root: &Path, events: &[(Notification, i64)]) -> io::Result<()> {
    let entries: Vec<_> = events
        .iter()
        .filter_map(|(n, window)| {
            Some(Pending {
                run: n.completion_id.clone()?,
                window: *window,
                notification: n.clone(),
            })
        })
        .collect();
    let path = path(root);
    pons_platform::fs::replace_private(
        &path,
        &path.with_extension(format!("tmp.{}", std::process::id())),
        &serde_json::to_vec(&entries)?,
        false,
    )
}

fn decode(root: &Path, bytes: &[u8]) -> io::Result<Vec<(Notification, i64)>> {
    let entries: Vec<Pending> = serde_json::from_slice(bytes)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| {
            let mut n = entry.notification;
            if n.kind != NotifyKind::AgentFinished
                || Path::new(&n.repo) != root
                || n.lane.as_deref().is_none_or(str::is_empty)
                || entry.run.is_empty()
                || entry.window < 0
            {
                return None;
            }
            n.completion_id = Some(entry.run);
            Some((n, entry.window))
        })
        .collect())
}

pub(super) fn load(root: &Path) -> io::Result<Vec<(Notification, i64)>> {
    match std::fs::read(path(root)) {
        Ok(bytes) => decode(root, &bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub(super) fn clear(root: &Path) {
    if let Err(e) = std::fs::remove_file(path(root))
        && e.kind() != io::ErrorKind::NotFound
    {
        super::log(&format!(
            "chat: clearing worker batch for {}: {e}",
            root.display()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_keeps_local_identity_and_original_window_only_for_matching_workers() {
        let mut n = pons_core::notify::sample(NotifyKind::AgentFinished);
        n.repo = "one".into();
        n.lane = Some("worker".into());
        let record = |n: Notification| Pending {
            run: "r1".into(),
            window: 12345,
            notification: n,
        };
        let mut other = n.clone();
        other.kind = NotifyKind::ApprovalNeeded;
        let raw = serde_json::to_vec(&[record(n.clone()), record(other)]).unwrap();
        assert!(decode(Path::new("two"), &raw).unwrap().is_empty());
        n.completion_id = Some("r1".into());
        assert_eq!(decode(Path::new("one"), &raw).unwrap(), [(n, 12345)]);
        assert!(decode(Path::new("one"), &raw[..10]).is_err());
    }
}
