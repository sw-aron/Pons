//! Records for the M5 agent controls kept in the metadata store: handoff
//! notes and the landing queue.

use serde::{Deserialize, Serialize};

/// What an actor (usually an agent finishing a session) left for whoever
/// picks the lane up next: what's done, what's next, gotchas.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffNote {
    pub lane: String,
    pub text: String,
    /// Who wrote it, as `kind:name[@model]`.
    pub actor: String,
    /// The lane's change when the note was written.
    pub change_id: String,
    /// Unix seconds.
    pub updated_at: i64,
}

/// Where a lane is in the landing queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueStatus {
    /// Waiting for `pons queue run`.
    Queued,
    /// The last run couldn't land it; `reason` says why. Re-add to retry.
    Failed,
}

impl QueueStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            QueueStatus::Queued => "queued",
            QueueStatus::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "queued" => Some(QueueStatus::Queued),
            "failed" => Some(QueueStatus::Failed),
            _ => None,
        }
    }
}

/// One lane waiting to land.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    pub lane: String,
    /// Order in the queue (lower lands first).
    pub position: i64,
    pub status: QueueStatus,
    /// Why the last run failed to land it.
    pub reason: Option<String>,
    /// Unix seconds.
    pub added_at: i64,
    pub updated_at: i64,
}
