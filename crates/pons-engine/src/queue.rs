//! The landing queue's state. Running it (sync, test, land, next) happens in
//! the caller's process, in `pons-api`, so long checks never block the
//! daemon; this module only keeps the list.

use pons_core::QueueEntry;

use crate::error::{Error, Result};
use crate::repo::{PonsRepo, now};

impl PonsRepo {
    /// Queue lanes to land, in order. Lanes already queued keep their place;
    /// failed ones are reset to `queued`.
    pub fn queue_add(&self, lanes: &[String]) -> Result<Vec<QueueEntry>> {
        if lanes.is_empty() {
            return Err(Error::Invalid("name at least one lane to queue".into()));
        }
        for lane in lanes {
            self.require_lane(lane)?;
        }
        for lane in lanes {
            self.meta.queue_add(lane, now())?;
        }
        self.queue_list()
    }

    /// The queue, in landing order.
    pub fn queue_list(&self) -> Result<Vec<QueueEntry>> {
        Ok(self.meta.queue_list()?)
    }

    /// Take a lane out of the queue.
    pub fn queue_remove(&self, lane: &str) -> Result<Vec<QueueEntry>> {
        if !self.meta.queue_remove(lane)? {
            return Err(Error::Invalid(format!("lane {lane:?} isn't queued")));
        }
        self.queue_list()
    }

    /// Mark a queued lane as failed, with the reason.
    pub fn queue_fail(&self, lane: &str, reason: &str) -> Result<Vec<QueueEntry>> {
        if !self.meta.queue_fail(lane, reason, now())? {
            return Err(Error::Invalid(format!("lane {lane:?} isn't queued")));
        }
        self.queue_list()
    }
}
