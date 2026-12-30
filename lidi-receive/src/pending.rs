//! Blocks that wait for the start of their transfer, which another port may still bring

use crate::places;
use lidi_protocol as protocol;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

pub type Queue = (
    crossbeam_channel::Sender<places::QueuedBlock>,
    crossbeam_channel::Receiver<places::QueuedBlock>,
);

pub struct Pending {
    since: Instant,
    pub queue: Queue,
    /// Whether the queue has the end of the transfer.
    pub ended: bool,
}

/// The transfers that wait for their start.
pub struct PendingStarts {
    transfers: HashMap<protocol::ClientId, Pending>,
    /// How long they wait at most, if there is a limit.
    limit: Option<Duration>,
}

impl PendingStarts {
    pub fn new(limit: Option<Duration>) -> Self {
        Self {
            transfers: HashMap::new(),
            limit,
        }
    }

    /// Adds `block` to its transfer, whose queue is made by `new_queue` if it has none yet. If
    /// the queue is full, the transfer no longer waits and its blocks are dropped.
    pub fn add(
        &mut self,
        block: places::QueuedBlock,
        new_queue: impl FnOnce() -> Queue,
    ) -> Result<(), crossbeam_channel::TrySendError<places::QueuedBlock>> {
        let client_id = block.client_id();
        let is_end = matches!(block.block_type(), Ok(protocol::BlockType::End));
        let pending = self.transfers.entry(client_id).or_insert_with(|| Pending {
            since: Instant::now(),
            queue: new_queue(),
            ended: false,
        });
        pending.ended |= is_end;
        let added = pending.queue.0.try_send(block);
        if added.is_err() {
            self.transfers.remove(&client_id);
        }
        self.report();
        added
    }

    /// Transfer `client_id`, which no longer waits.
    pub fn take(&mut self, client_id: protocol::ClientId) -> Option<Pending> {
        let pending = self.transfers.remove(&client_id);
        self.report();
        pending
    }

    /// When the first of the transfers has waited too long.
    pub fn due(&self) -> Option<Instant> {
        let since = self.transfers.values().map(|pending| pending.since).min()?;
        since.checked_add(self.limit?)
    }

    /// Drops the blocks of the transfers that have waited too long at `now`, and returns those.
    pub fn expire(&mut self, now: Instant) -> Vec<protocol::ClientId> {
        let Some(limit) = self.limit else {
            return Vec::new();
        };
        self.drop_if(|pending| now.saturating_duration_since(pending.since) >= limit)
    }

    /// Drops all blocks, and returns the transfers that waited.
    pub fn clear(&mut self) -> Vec<protocol::ClientId> {
        self.drop_if(|_| true)
    }

    fn drop_if(&mut self, condition: impl Fn(&Pending) -> bool) -> Vec<protocol::ClientId> {
        let dropped = self
            .transfers
            .extract_if(|_, pending| condition(pending))
            .map(|(client_id, _)| client_id)
            .collect::<Vec<_>>();
        if !dropped.is_empty() {
            self.report();
        }
        dropped
    }

    // Without metrics, nothing is left of it.
    #[cfg_attr(
        not(feature = "prometheus"),
        allow(clippy::unused_self, clippy::missing_const_for_fn)
    )]
    fn report(&self) {
        #[cfg(feature = "prometheus")]
        #[allow(clippy::cast_precision_loss)]
        metrics::gauge!("lidi_receive_pending_start_count").set(self.transfers.len() as f64);
    }
}
