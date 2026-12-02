//! Handoff notes: what an actor leaves for whoever picks up a lane next.

use pons_core::{Actor, HandoffNote};

use crate::error::{Error, Result};
use crate::repo::{PonsRepo, now};

impl PonsRepo {
    /// A lane's handoff note, if it has one.
    pub fn note(&self, lane: &str) -> Result<Option<HandoffNote>> {
        self.require_lane(lane)?;
        Ok(self.meta.get_note(lane)?)
    }

    /// Set (replace) a lane's handoff note. `actor` is `kind:name[@model]`.
    pub fn set_note(&self, lane: &str, text: &str, actor: &str) -> Result<HandoffNote> {
        let record = self.require_lane(lane)?;
        if text.trim().is_empty() {
            return Err(Error::Invalid(
                "a handoff note needs text (use --clear to remove it)".into(),
            ));
        }
        let actor: Actor = actor.parse().map_err(|e: pons_core::ParseError| {
            Error::Invalid(format!("bad actor {actor:?}: {}", e.0))
        })?;
        let note = HandoffNote {
            lane: lane.to_owned(),
            text: text.trim().to_owned(),
            actor: actor.to_string(),
            change_id: record.change_id,
            updated_at: now(),
        };
        self.meta.set_note(&note)?;
        Ok(note)
    }

    /// Remove a lane's handoff note; returns whether it had one.
    pub fn clear_note(&self, lane: &str) -> Result<bool> {
        self.require_lane(lane)?;
        Ok(self.meta.clear_note(lane)?)
    }
}
