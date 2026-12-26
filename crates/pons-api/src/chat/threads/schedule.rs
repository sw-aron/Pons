//! Host-wide round robin for independent conversation workers. Every MCP
//! process competes on the same short election, never on a provider call.
use super::*;
use pons_platform::private;
use std::time::{Duration, Instant};

const LIMIT: usize = 6;
const MAX_TICKETS: usize = 64;

#[derive(Serialize, Deserialize)]
struct Ticket {
    slot: usize,
    owner: String,
    starting: bool,
}

fn elect(queue: &mut [Ticket], slot: usize, live: impl FnOnce() -> usize) -> bool {
    if queue.iter().find(|t| !t.starting).map(|t| t.slot) != Some(slot)
        || queue.iter().filter(|t| t.starting).count() + live() >= LIMIT
    {
        return false;
    }
    let winner = queue.iter_mut().find(|t| t.slot == slot).unwrap();
    winner.starting = true;
    let owner = winner.owner.clone();
    // Stable partition preserves FIFO within each conversation.
    queue.sort_by_key(|t| t.owner == owner);
    true
}

fn poll(
    dir: &Path,
    owner: &str,
    claim: &mut Option<(usize, fs::File)>,
    live: impl FnOnce() -> usize,
) -> std::io::Result<bool> {
    let gate = private::append(&dir.join("gate"))?;
    match gate.try_lock() {
        Ok(()) => (),
        Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    let path = dir.join("queue.json");
    let queue: Vec<Ticket> = match fs::read(&path) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let open = |slot| private::append(&dir.join(format!("ticket-{slot}")));
    let before = queue.len();
    let mut active = Vec::new();
    for ticket in queue {
        // The OS releases tickets on cancellation or process exit. Reap
        // before reusing a number, while no new claimant can enter.
        match open(ticket.slot)?.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => active.push(ticket),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    let mut changed = before != active.len();
    if claim.is_none() {
        let slot = (0..MAX_TICKETS)
            .find(|s| !active.iter().any(|t| t.slot == *s))
            .ok_or_else(|| std::io::Error::other("host worker queue full"))?;
        let file = open(slot)?;
        file.try_lock()?;
        *claim = Some((slot, file));
        active.push(Ticket {
            slot,
            owner: owner.into(),
            starting: false,
        });
        changed = true;
    }
    let won = elect(&mut active, claim.as_ref().unwrap().0, live);
    if changed || won {
        let tmp = dir.join("queue.tmp");
        private::write(&tmp, serde_json::to_vec(&active)?)?;
        fs::rename(tmp, path)?;
    }
    Ok(won)
}

pub(super) async fn acquire(
    root: &Path,
    valid: impl Fn() -> Result<(), String>,
) -> Result<fs::File, String> {
    let dir = registry::pons_home().join("threads/scheduler");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let owner = fingerprint(&root_string(root));
    let mut claim = None;
    let start = Instant::now();
    loop {
        valid()?;
        if start.elapsed() >= Duration::from_secs(30) {
            return Err("host worker capacity still busy. Retry after a worker finishes".into());
        }
        if poll(&dir, &owner, &mut claim, agents::live_conversation_workers)
            .map_err(|e| format!("worker scheduling unavailable: {e}"))?
        {
            return Ok(claim.unwrap().1);
        }
        tokio::time::sleep(Duration::from_millis(125)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_robin_and_dead_waiters_across_independent_file_handles() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut claims = [None, None, None, None, None];
        for (i, owner) in ["a", "a", "cancel", "b", "b"].iter().enumerate() {
            assert!(!poll(dir, owner, &mut claims[i], || LIMIT).unwrap());
        }
        claims[2] = None;
        for (i, owner) in [(0, "a"), (3, "b"), (1, "a"), (4, "b")] {
            assert!(poll(dir, owner, &mut claims[i], || LIMIT - 1).unwrap());
            assert!(!poll(dir, "c", &mut claims[2], || LIMIT - 1).unwrap());
            claims[2] = None;
            claims[i] = None;
        }
    }
}
